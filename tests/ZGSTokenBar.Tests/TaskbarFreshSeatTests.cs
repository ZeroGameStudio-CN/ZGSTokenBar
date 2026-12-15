using System.Drawing;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

internal static class TaskbarFreshSeatTests
{
    private const BindingFlags Instance = BindingFlags.Instance | BindingFlags.NonPublic;
    private const int ThreeRingDockWidth = 222;
    internal static void Run()
    {
        var context = SynchronizationContext.Current;
        try
        {
            // Read-only placement decisions against a synthetic row: no real taskbar or input.
            var row = new Rectangle(0, 1000, 1920, 48);
            var tray = new Rectangle(1700, 1000, 220, 48);
            var apps = new Rectangle(1200, 1000, 400, 48);
            var seat = new Rectangle(18, 1002, 600, 44);
            nint parent = 123;
            var track = new TaskbarPlacement.PlacementTrack("fixture", new(0, 0, 1920, 1048), true, true, 6, 1094, 1002)
                { TaskbarWindow = parent, TaskbarBounds = row, TrayBounds = tray };
            Check(TaskbarPlacement.LargestGapWidth(track, [apps, tray]) == 1188
                && TaskbarPlacement.LargestGapWidth(track, [apps, tray], extraClearance: 8) == 1180
                && TaskbarPlacement.LargestGapWidth(track, [new(200, 1000, 400, 48), tray]) == 1088
                && TaskbarPlacement.LargestGapWidth(track, [new(0, 1000, 1700, 48), tray]) <= 0,
                "LargestGapWidth measures left/right clear gaps and handles crowded rows.");
            using var bar = new BarForm(new AppSettings(), QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: 96);
            Set("_embedRequested", true); Set("_taskbarDocked", true); Set("_watchedTaskbar", parent);
            Set("_taskbarRowOverlayFor", parent); Set("_taskbarRowKey", (parent, row, tray));
            Set("_taskbarRowProbePending", true);
            var now = Environment.TickCount64;
            var state = (TaskbarRowStability)typeof(BarForm).GetField("_taskbarRowStability", Instance)!.GetValue(bar)!;
            state.OnLayoutChanged(now - 550);
            var obsolete = state.LayoutRevision;
            state.OnLayoutChanged(now - 50);
            Check(!state.ConfirmLayout(obsolete), "A read crossed by a later notice cannot authorize attachment.");
            Set("_taskbarRowSample", (new Rectangle[] { apps, tray }, now - 80));
            Check(Safe(seat.Size), "A fresh clear reading keeps the existing unchanged seat during a layout-notice burst.");
            Check(state.AwaitingLayout, "Retaining a seat never confirms an obsolete layout revision.");
            Set("_taskbarRowOverlayFor", (nint)0);
            Check(!Safe(seat.Size), "A fresh but unconfirmed read cannot attach or move into a row.");
            Set("_taskbarRowOverlayFor", parent);
            Set("_taskbarRowSample", (new Rectangle[] { new(550, 1000, 300, 48), tray }, Environment.TickCount64));
            Check(!Safe(seat.Size), "A real button overlap still leaves the row immediately.");
            Set("_taskbarRowSample", (new Rectangle[] { apps, tray }, Environment.TickCount64 - 700));
            Check(!Safe(seat.Size), "Missing fresh evidence cannot retain stale geometry indefinitely.");
            Set("_taskbarRowSample", (new Rectangle[] { apps, tray }, Environment.TickCount64));
            Check(!Safe(new Size(seat.Width + 20, seat.Height)), "An unverified resize cannot use the old seat.");
            Set("_taskbarRowSample", ((Rectangle[]?)null, Environment.TickCount64));
            Check(!Safe(seat.Size), "An unavailable read is never a successful clear gap.");

            AdaptiveGapFitting();
            CrowdedRowStaysEmbeddedInTaskbar();
            foreach (var dpi in new[] { 96, 192 })
                foreach (var overlay in new[] { false, true })
                    OverflowClickKeepsRow(dpi, overlay);
            ProbeBurstDoesNotStarveAndFailuresEscalate();
            ExplorerRestartAndNativeVisibilityRecovery();

            void Set(string name, object value) => typeof(BarForm).GetField(name, Instance)!.SetValue(bar, value);
            bool Safe(Size size)
            {
                object?[] args = [track, size, seat.Location, seat, false, Point.Empty, "", false, false];
                return (bool)typeof(BarForm).GetMethod("TryGetSafeRowLocation", Instance)!.Invoke(bar, args)!;
            }
        }
        finally { SynchronizationContext.SetSynchronizationContext(context); }
    }

    private static void AdaptiveGapFitting()
    {
        var now = DateTimeOffset.UtcNow;
        QuotaCard Card(string key, double used) => new(key, ProviderKind.Codex, "Codex · " + key, "pro", "#10a37f", true,
            [new("7d", used, now.AddDays(3), TimeSpan.FromDays(7))]) { HasAccountIdentity = true };
        var snapshot = new QuotaSnapshot(
            [Card("1", 20), Card("2", 30), Card("3", 40)],
            [new(ProviderKind.Codex, true, "fixture", ProviderHealthCode.Current)],
            now);
        using var bar = new BarForm(new AppSettings { TaskbarDocked = true, EnableAnimations = false },
            snapshot, renderOnly: true, renderDpi: 96, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
        bar.SetPluginMiniCards([
            new(RouterPlugin.Id, "Router", RouterModuleTests.Card("idle"), new Dictionary<string, string>())]);
        Check(bar.Width == ThreeRingDockWidth && bar.TaskbarFitRingCap is null, "Compact 3-ring dock starts unconstrained.");
        Check(bar.TryAdaptTaskbarRingCap(211) && bar.TaskbarFitRingCap == 2 && bar.Width == 211, "Tight gap shrinks dock to 2 rings.");
        Check(bar.TryAdaptTaskbarRingCap(175) && bar.TaskbarFitRingCap == 1 && bar.Width == 175, "Tighter gap shrinks dock to 1 ring.");
        Check(bar.TryAdaptTaskbarRingCap(143) && bar.TaskbarFitRingCap == 0 && !bar.TaskbarUltraCompact && bar.Width == 143, "Minimal gap folds all rings into +N.");
        Check(bar.TryAdaptTaskbarRingCap(95) && bar.TaskbarUltraCompact && bar.Width == GlassDockLayout.UltraCompactWidth,
            "Narrow gap below the monitor width drops into ultra-compact (+N + tok/s) mode.");
        Check(!bar.TryAdaptTaskbarRingCap(40) && bar.TaskbarUltraCompact && bar.Width == GlassDockLayout.UltraCompactWidth,
            "Falling below ultra-compact width keeps ultra-compact instead of bloating back to overlay.");
        Check(!bar.TryAdaptTaskbarRingCap(151) && bar.TaskbarUltraCompact,
            "Expanding out of ultra-compact obeys 16px hysteresis.");
        Check(bar.TryAdaptTaskbarRingCap(159) && !bar.TaskbarUltraCompact && bar.TaskbarFitRingCap == 0 && bar.Width == 143,
            "Sufficient clearance expands out of ultra-compact back to 0 rings + monitors.");
        Check(!bar.TryAdaptTaskbarRingCap(181) && bar.TaskbarFitRingCap == 0, "Expansion obeys 16px hysteresis.");
        Check(bar.TryAdaptTaskbarRingCap(191) && bar.TaskbarFitRingCap == 1 && bar.Width == 175, "Sufficient clearance expands back one ring.");
        Check(bar.TryAdaptTaskbarRingCap(238) && bar.TaskbarFitRingCap is null && !bar.TaskbarUltraCompact && bar.Width == ThreeRingDockWidth, "Full clearance removes cap cleanly.");
        Check(bar.TryAdaptTaskbarRingCap(175) && bar.TaskbarFitRingCap == 1, "Re-shrinks cleanly.");
        bar.SetGlassExpandedForAcceptance(true);
        var expandedWidth = bar.Width;
        Check(!bar.TryAdaptTaskbarRingCap(143) && bar.Width == expandedWidth, "Explicit +N expansion is never suppressed by gap cap.");
        bar.SetGlassExpandedForAcceptance(false);
        Check(bar.TryAdaptTaskbarRingCap(null) && bar.TaskbarFitRingCap is null && !bar.TaskbarUltraCompact && bar.Width == ThreeRingDockWidth,
            "Clearing the gap cap restores full rings.");
    }

    private static void CrowdedRowStaysEmbeddedInTaskbar()
    {
        var now = DateTimeOffset.UtcNow;
        QuotaCard Card(string key, double used) => new(key, ProviderKind.Codex, "Codex · " + key, "pro", "#10a37f", true,
            [new("7d", used, now.AddDays(3), TimeSpan.FromDays(7))]) { HasAccountIdentity = true };
        var snapshot = new QuotaSnapshot(
            [Card("1", 20), Card("2", 30), Card("3", 40)],
            [new(ProviderKind.Codex, true, "fixture", ProviderHealthCode.Current)],
            now);
        using var parent = new Form
        {
            FormBorderStyle = FormBorderStyle.None,
            ShowInTaskbar = false,
            StartPosition = FormStartPosition.Manual,
            Bounds = new(-30000, -30000, 1920, 48),
            Opacity = 0,
        };
        parent.Show();
        using var bar = new BarForm(new AppSettings { TaskbarDocked = true, EnableAnimations = false },
            snapshot, renderOnly: true, renderDpi: 96, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex })
            { Location = new(-29000, -30000), Opacity = 0 };
        bar.Show();
        Application.DoEvents();
        PluginMiniCardView[] monitorCards =
        [
            new(RouterPlugin.Id, "Router", RouterModuleTests.Card("idle"), new Dictionary<string, string>()),
        ];
        bar.SetPluginMiniCards(monitorCards);
        Check(TaskbarEmbedding.TryGetScreenBounds(parent.Handle, out var row), "Crowded fixture has real row geometry.");
        var tray = new Rectangle(row.Right - 220, row.Top, 220, row.Height);
        var screen = new Rectangle(row.Left, row.Bottom - 1080, row.Width, 1080);
        var reserved = true;
        Set("_embedRequested", true);
        Set("_taskbarDocked", true);
        Set("_watchedTaskbar", parent.Handle);
        Set("_taskbarRowKey", (parent.Handle, row, tray));
        Set("_taskbarRowProbePending", true);
        Set("_primaryTaskbarProbe", (Func<nint>)(() => parent.Handle));
        Set("_fullscreenWindowProbe", (Func<string?, bool>)(_ => false));
        Set("_reservedTaskbarRowProbe", (Func<TaskbarPlacement.PlacementTrack, bool>)(_ => reserved));
        var track = new TaskbarPlacement.PlacementTrack("fixture", screen, true, true, row.Left + 6, tray.Left - bar.Width - 6,
            row.Top + (row.Height - bar.Height) / 2) { TaskbarWindow = parent.Handle, TaskbarBounds = row, TrayBounds = tray };
        var anchor = new Point(row.Left + 900, track.Fixed);

        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, 500, row.Height), tray },
            Environment.TickCount64 - TaskbarRowStability.ReturnDelayMs));
        Place();
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, 500, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && bar.EmbeddedInTaskbar && bar.TaskbarEmbedStatus == "embedded"
            && bar.Width == ThreeRingDockWidth && !bar.TaskbarUltraCompact,
            "Open row embeds at full ring width.");

        bar.SetPluginMiniCards([]);
        Place();
        var smallerSeat = bar.ScreenBounds;
        Check(smallerSeat.Width < ThreeRingDockWidth, "Removing monitors creates a smaller confirmed bar.");
        Set("_taskbarRowSample", ((Rectangle[]?)null, Environment.TickCount64));
        bar.SetPluginMiniCards(monitorCards);
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified && bar.ScreenBounds == smallerSeat,
            "A content-driven expansion waits at the displayed size while the layout is unavailable.");
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, 500, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified && bar.Width == ThreeRingDockWidth,
            "The deferred expansion fits into the next confirmed layout.");

        // Crowded taskbar: leave zero clear gap anywhere in the row.
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, tray.Left - row.Left, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && bar.EmbeddedInTaskbar && bar.TaskbarEmbedStatus == "embedded:crowded"
            && bar.TaskbarUltraCompact && bar.Width == GlassDockLayout.UltraCompactWidth
            && row.Contains(bar.ScreenBounds) && bar.ScreenBounds.Right <= tray.Left
            && bar.ObserveDockHealth() == true,
            "Full taskbar shrinks to ultra-compact (+N + tok/s) and pins inside Shell_TrayWnd left of the tray.");

        // Open a 100px gap: fits ultra-compact with no icon overlap, transitioning cleanly out of crowded state.
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, tray.Left - row.Left - 112, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && bar.EmbeddedInTaskbar && bar.TaskbarEmbedStatus == "embedded"
            && bar.TaskbarUltraCompact && bar.Width == GlassDockLayout.UltraCompactWidth,
            "Moderate gap keeps ultra-compact in the clear gap without overlap.");

        // Reopen wide space: expands back to full ring dock cleanly.
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, 500, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && bar.EmbeddedInTaskbar && bar.TaskbarEmbedStatus == "embedded"
            && !bar.TaskbarUltraCompact && bar.TaskbarFitRingCap is null && bar.Width == ThreeRingDockWidth,
            "Reopened taskbar space restores rings seamlessly.");

        // Detach + refuse native SetParent on crowded row: stays in reserved row as overlay:crowded, never covers unreserved row.
        typeof(BarForm).GetMethod("DetachFromTaskbar", Instance)!.Invoke(bar, ["fixture-detach"]);
        Set("_embedIncompatibleTaskbar", parent.Handle);
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, tray.Left - row.Left, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && !bar.EmbeddedInTaskbar && bar.TaskbarEmbedStatus == "overlay:crowded"
            && row.Contains(bar.ScreenBounds) && bar.ObserveDockHealth() == true,
            "Reserved crowded row uses overlay:crowded when native attach is refused.");

        reserved = false;
        Place();
        Check(bar.Visible && !row.IntersectsWith(bar.ScreenBounds) && !bar.TaskbarUltraCompact,
            "Unreserved auto-hide row never receives a top-level crowded overlay.");

        void Set(string field, object value) => typeof(BarForm).GetField(field, Instance)!.SetValue(bar, value);
        void Place() => typeof(BarForm).GetMethod("ApplyDockedTarget", Instance)!.Invoke(bar, [track, bar.Size, anchor, true]);
    }

    private static void OverflowClickKeepsRow(int dpi, bool overlay)
    {
        var scale = dpi / 96;
        var now = DateTimeOffset.UtcNow;
        var cards = Enumerable.Range(0, 8).Select(i => new QuotaCard($"acct-{i}", ProviderKind.Codex,
            $"Quota {i}", "pro", "#10a37f", true, [new("7d", 20 + i, now.AddDays(2), TimeSpan.FromDays(7))])
            { HasAccountIdentity = true }).ToArray();
        var snapshot = new QuotaSnapshot(cards, [new(ProviderKind.Codex, true, "fixture", ProviderHealthCode.Current)], now);
        using var parent = new Form { FormBorderStyle = FormBorderStyle.None, ShowInTaskbar = false,
            StartPosition = FormStartPosition.Manual, Bounds = new(-30000, -30000, 1040, 48 * scale), Opacity = 0 };
        parent.Show();
        using var bar = new BarForm(new AppSettings { TaskbarDocked = true, EnableAnimations = false, GlassDockMaxRings = 2 },
            snapshot, renderOnly: true, renderDpi: dpi, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex })
            { Location = new(-29500, -30000), Opacity = 0 };
        bar.Show();
        Application.DoEvents();
        Check(TaskbarEmbedding.TryGetScreenBounds(parent.Handle, out var row), "Overflow fixture has a real row.");
        var tray = new Rectangle(row.Right - 100 * scale, row.Top, 100 * scale, row.Height);
        var screen = new Rectangle(row.Left, row.Bottom - 1080 * scale, row.Width, 1080 * scale);
        var track = new TaskbarPlacement.PlacementTrack("fixture", screen, true, true, row.Left + 6,
            tray.Left - bar.Width - 6, row.Top + (row.Height - bar.Height) / 2)
            { TaskbarWindow = parent.Handle, TaskbarBounds = row, TrayBounds = tray };
        // Keep enough room to grow right from the same seat on a small virtual display.
        var anchor = track.LocationAt(0);
        Set("_embedRequested", true);
        Set("_watchedTaskbar", parent.Handle);
        Set("_taskbarRowKey", (parent.Handle, row, tray));
        Set("_taskbarRowProbePending", true);
        Set("_primaryTaskbarProbe", (Func<nint>)(() => parent.Handle));
        Set("_fullscreenWindowProbe", (Func<string?, bool>)(_ => false));
        Set("_reservedTaskbarRowProbe", (Func<TaskbarPlacement.PlacementTrack, bool>)(_ => true));
        if (overlay) Set("_embedIncompatibleTaskbar", parent.Handle);
        Rectangle[] obstacles = [tray];
        Sample(Environment.TickCount64 - TaskbarRowStability.ReturnDelayMs);
        Place();
        Sample(Environment.TickCount64);
        Place();
        var seat = bar.ScreenBounds;
        var changes = new List<bool>();
        var visibilityChanges = 0;
        bar.GlassExpandedChanged += (_, expanded) => changes.Add(expanded);
        bar.VisibleChanged += (_, _) => visibilityChanges++;
        ClickChip();
        Place();
        var expandedSeat = bar.ScreenBounds;
        Check(changes.SequenceEqual([true]) && expandedSeat.Width > seat.Width
            && expandedSeat.Location == seat.Location && row.Contains(expandedSeat),
            $"Clicking +N expands at the same seat on the taskbar at {dpi} DPI with overlay={overlay}. Row {row}, seat {seat}, expanded {expandedSeat}.");
        ClickChip();
        Place();
        Check(changes.SequenceEqual([true, false]) && bar.ScreenBounds == seat,
            $"Collapsing restores the seat at {dpi} DPI with overlay={overlay}. Expected {seat}, got {bar.ScreenBounds}.");
        var stability = (TaskbarRowStability)Get("_taskbarRowStability")!;
        stability.OnLayoutChanged(Environment.TickCount64);
        ClickChip();
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && bar.ScreenBounds.Width == expandedSeat.Width
            && row.Contains(bar.ScreenBounds) && visibilityChanges == 0 && changes.SequenceEqual([true, false, true]),
            "An unconfirmed taskbar layout still expands in-row without detaching or flickering.");
        ClickChip();
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && bar.ScreenBounds == seat
            && visibilityChanges == 0 && changes.SequenceEqual([true, false, true, false]),
            $"Collapsing while layout is still unconfirmed restores the original in-row seat (dpi={dpi}, overlay={overlay}, visible={bar.Visible}, native={bar.NativeTaskbarParentVerified}, bounds={bar.ScreenBounds}, seat={seat}, visChanges={visibilityChanges}, status={bar.TaskbarEmbedStatus}, changes=[{string.Join(',', changes)}]).");

        stability.ConfirmLayout(stability.LayoutRevision);
        obstacles = [new Rectangle(seat.Right + 7 * scale, row.Top, tray.Left - seat.Right - 7 * scale, row.Height), tray];
        Sample(Environment.TickCount64);
        ClickChip();
        Place();
        var overlapped = bar.ScreenBounds;
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && overlapped.Width == expandedSeat.Width
            && overlapped.Location == seat.Location && row.Contains(overlapped)
            && bar.TaskbarEmbedStatus == (overlay ? "overlay:crowded" : "embedded:crowded")
            && visibilityChanges == 0 && changes.SequenceEqual([true, false, true, false, true]),
            "A crowded row expands in place over sibling taskbar controls instead of popping out.");
        stability.OnLayoutChanged(Environment.TickCount64);
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && bar.ScreenBounds == overlapped,
            "A Shell layout notice keeps the expanded dock in the taskbar row.");
        stability.ConfirmLayout(stability.LayoutRevision);
        Sample(Environment.TickCount64);
        ClickChip();
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && bar.ScreenBounds == seat
            && changes.SequenceEqual([true, false, true, false, true, false]),
            "Collapsing from crowded expansion restores the original in-row seat.");

        // Seating flush left of the tray shifts expansion left inside the row instead of clipping or detaching,
        // and collapse restores the pre-expansion location next to the tray.
        const int gap = 6;
        obstacles = [tray];
        Sample(Environment.TickCount64);
        anchor = new Point(tray.Left - gap - seat.Width, seat.Y);
        typeof(BarForm).GetField("_overflowReturnSeat", Instance)!.SetValue(bar, null);
        Check(TaskbarPlacement.ShowAt(bar.Handle, anchor, seat.Size), "Bar moves beside the tray for leftward shift test.");
        Place();
        var trayAdjacentSeat = bar.ScreenBounds;
        obstacles = [new Rectangle(row.Left + 6, row.Top, Math.Max(1, trayAdjacentSeat.Left - row.Left - 13 * scale), row.Height), tray];
        Sample(Environment.TickCount64);
        ClickChip();
        Place();
        var shiftedExpanded = bar.ScreenBounds;
        var expectedLeft = Math.Max(row.Left + gap, tray.Left - gap - expandedSeat.Width);
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && shiftedExpanded.Width == expandedSeat.Width
            && shiftedExpanded.Left == expectedLeft && shiftedExpanded.Right <= tray.Left - gap
            && row.Contains(shiftedExpanded),
            $"Near-tray crowded expansion shifts leftward inside the row at {dpi} DPI. Expected left {expectedLeft}, got {shiftedExpanded}.");
        ClickChip();
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && bar.ScreenBounds == trayAdjacentSeat,
            $"Collapsing after leftward shift restores {trayAdjacentSeat}, got {bar.ScreenBounds}.");

        // Only when the entire taskbar row is narrower than the expanded dock does +N open the multi-row ring popover.
        var narrowWidth = Math.Min(expandedSeat.Width - 20 * scale, seat.Width + tray.Width + 24 * scale);
        if (narrowWidth > seat.Width + tray.Width + 12 * scale)
        {
            parent.Width = narrowWidth;
            Application.DoEvents();
            Check(TaskbarEmbedding.TryGetScreenBounds(parent.Handle, out row), "Narrow row fixture has bounds.");
            tray = new Rectangle(row.Right - tray.Width, row.Top, tray.Width, row.Height);
            screen = new Rectangle(row.Left, row.Bottom - 1080 * scale, row.Width, 1080 * scale);
            track = new TaskbarPlacement.PlacementTrack("fixture", screen, true, true, row.Left + 6,
                tray.Left - seat.Width - 6, row.Top + (row.Height - seat.Height) / 2)
                { TaskbarWindow = parent.Handle, TaskbarBounds = row, TrayBounds = tray };
            anchor = track.LocationAt(0);
            obstacles = [tray];
            Set("_taskbarRowKey", (parent.Handle, row, tray));
            Sample(Environment.TickCount64);
            Check(TaskbarPlacement.ShowAt(bar.Handle, anchor, seat.Size), "Bar seats inside narrow row fixture.");
            Place();
            var narrowSeat = bar.ScreenBounds;
            var beforeCount = changes.Count;
            ClickChip();
            Check(Get("_overflowPopover") is GlassOverflowPopoverForm { ItemCount: 6, ColumnCount: > 0, RowCount: > 0 }
                && changes.Count == beforeCount && bar.ScreenBounds == narrowSeat
                && bar.NativeTaskbarParentVerified == !overlay,
                "Rows narrower than the full expanded dock fall back to the multi-row ring popover without moving the bar.");
        }

        var grid = GlassOverflowPopoverForm.ComputeGrid(24, 480, 320);
        Check(grid.Columns == 10 && grid.Rows == 3 && grid.Width <= 480,
            $"Multi-row overflow grid wraps 24 rings cleanly (got {grid.Columns}x{grid.Rows}, width {grid.Width}).");
        void ClickChip()
        {
            using var bitmap = new Bitmap(bar.Width, bar.Height);
            bar.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            var chip = (RectangleF)Get("_glassChipBounds")!;
            Check(!chip.IsEmpty, "Overflow toggle has a hit target.");
            bar.ActivateMiniTarget(new PointF(chip.Left + chip.Width / 2, chip.Top + chip.Height / 2));
        }
        void Sample(long stamp) => Set("_taskbarRowSample", (obstacles, stamp));
        void Place() => typeof(BarForm).GetMethod("ApplyDockedTarget", Instance)!.Invoke(bar, [track, bar.Size, anchor, true]);
        void Set(string field, object value) => typeof(BarForm).GetField(field, Instance)!.SetValue(bar, value);
        object? Get(string field) => typeof(BarForm).GetField(field, Instance)!.GetValue(bar);
    }

    private static void ProbeBurstDoesNotStarveAndFailuresEscalate()
    {
        using var fakeTray = new Form { ShowInTaskbar = false, StartPosition = FormStartPosition.Manual, Bounds = new(-30000, -30000, 400, 48), Opacity = 0 };
        fakeTray.Show();
        using var bar = new BarForm(new AppSettings { TaskbarDocked = true, EnableAnimations = false },
            QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: 96) { Location = new(-29500, -30000), Opacity = 0 };
        bar.Show();
        Set("_embedRequested", true);
        Set("_taskbarDocked", true);
        Set("_watchedTaskbar", fakeTray.Handle);
        Set("_taskbarRowHook", (nint)0);
        Set("_taskbarRowProbeAfter", 0L);

        var onChanged = typeof(BarForm).GetMethod("OnTaskbarRowChanged", Instance)!;
        onChanged.Invoke(bar, [(nint)0, 0x8000u, fakeTray.Handle, 0, 0, 0u, 0u]);
        var firstDeadline = (long)Get("_taskbarRowProbeAfter")!;
        Check(firstDeadline > 0, "Initial taskbar notice schedules a settle probe deadline.");
        Thread.Sleep(15);
        onChanged.Invoke(bar, [(nint)0, 0x8003u, fakeTray.Handle, 0, 0, 0u, 0u]);
        var secondDeadline = (long)Get("_taskbarRowProbeAfter")!;
        Check(secondDeadline == firstDeadline, "Subsequent notices during the debounce window do not starve the pending probe.");
        Application.DoEvents();

        var handleFailure = typeof(BarForm).GetMethod("HandleEmbedAttachFailure", Instance)!;
        handleFailure.Invoke(bar, [fakeTray.Handle, "setparent-failed:5"]);
        Check(bar.TaskbarLastEmbedFailure == "setparent-failed:5" && (nint)Get("_embedIncompatibleTaskbar")! == 0,
            "First SetParent failure records diagnostic without blacklisting the taskbar.");
        handleFailure.Invoke(bar, [fakeTray.Handle, "setparent-failed:5"]);
        Check((nint)Get("_embedIncompatibleTaskbar")! == 0, "Second SetParent failure still allows retry.");
        handleFailure.Invoke(bar, [fakeTray.Handle, "setparent-failed:5"]);
        Check((nint)Get("_embedIncompatibleTaskbar")! == fakeTray.Handle, "Three consecutive SetParent failures isolate the taskbar tray handle.");
        handleFailure.Invoke(bar, [fakeTray.Handle + 1, "setparent-failed:5"]);
        Check((int)Get("_embedFailureCount")! == 1 && (nint)Get("_embedIncompatibleTaskbar")! == fakeTray.Handle,
            "A new tray handle resets failure backoff tracking cleanly.");

        void Set(string name, object value) => typeof(BarForm).GetField(name, Instance)!.SetValue(bar, value);
        object? Get(string name) => typeof(BarForm).GetField(name, Instance)!.GetValue(bar);
    }

    private static void ExplorerRestartAndNativeVisibilityRecovery()
    {
        using var parent = new Form
        {
            FormBorderStyle = FormBorderStyle.None,
            ShowInTaskbar = false,
            StartPosition = FormStartPosition.Manual,
            Bounds = new(-30000, -30000, 1920, 48),
            Opacity = 0,
        };
        parent.Show();
        using var bar = new BarForm(new AppSettings { TaskbarDocked = true, EnableAnimations = false },
            QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: 96)
            { Location = new(-29000, -30000), Opacity = 0 };
        bar.Show();
        Application.DoEvents();
        Check(TaskbarEmbedding.TryGetScreenBounds(parent.Handle, out var row), "Recovery fixture has row bounds.");
        var tray = new Rectangle(row.Right - 220, row.Top, 220, row.Height);
        var screen = new Rectangle(row.Left, row.Bottom - 1080, row.Width, 1080);
        var track = new TaskbarPlacement.PlacementTrack("fixture", screen, true, true, row.Left + 6, tray.Left - bar.Width - 6,
            row.Top + (row.Height - bar.Height) / 2) { TaskbarWindow = parent.Handle, TaskbarBounds = row, TrayBounds = tray };
        var anchor = new Point(row.Left + 900, track.Fixed);
        Set("_embedRequested", true);
        Set("_taskbarDocked", true);
        Set("_watchedTaskbar", parent.Handle);
        Set("_taskbarRowKey", (parent.Handle, row, tray));
        Set("_taskbarRowProbePending", true);
        Set("_primaryTaskbarProbe", (Func<nint>)(() => parent.Handle));
        Set("_fullscreenWindowProbe", (Func<string?, bool>)(_ => false));
        Set("_reservedTaskbarRowProbe", (Func<TaskbarPlacement.PlacementTrack, bool>)(_ => true));
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, 400, row.Height), tray },
            Environment.TickCount64 - TaskbarRowStability.ReturnDelayMs));
        Place();
        Set("_taskbarRowSample", (new Rectangle[] { new(row.Left, row.Top, 400, row.Height), tray }, Environment.TickCount64));
        Place();
        Check(bar.Visible && bar.EmbeddedInTaskbar && TaskbarEmbedding.IsVisible(bar.Handle),
            "Recovery fixture starts embedded and natively visible.");

        // 1. Native visibility drift: WinForms still reports Visible=true while Win32 WS_VISIBLE was cleared.
        var styleBefore = GetWindowLongPtrNative(bar.Handle, -16).ToInt64();
        _ = SetWindowLongPtrNative(bar.Handle, -16, (nint)(styleBefore & ~0x10000000L));
        Check(bar.Visible && !TaskbarEmbedding.IsVisible(bar.Handle), "Fixture hides native window while managed Visible remains true.");
        Place();
        Check(bar.Visible && TaskbarEmbedding.IsVisible(bar.Handle) && bar.ObserveDockHealth() == true,
            "ApplyDockedTarget restores native WS_VISIBLE when managed Visible stayed true.");

        // 2. Race during Explorer crash: DetachFromTaskbar("taskbar-lost") clears _embedParent BEFORE WM_DESTROY arrives.
        var watchdogTick = typeof(BarForm).GetMethod("EmbedWatchdogTick", Instance)!;
        var onRecreated = typeof(BarForm).GetMethod("OnTaskbarRecreated", Instance)!;
        typeof(BarForm).GetMethod("DetachFromTaskbar", Instance)!.Invoke(bar, ["taskbar-lost"]);
        Check(bar.TaskbarEmbedStatus == "fallback:taskbar-lost", "Fixture detaches with taskbar-lost first.");
        var doomedHandle = bar.Handle;
        _ = DestroyWindowNative(doomedHandle);
        Application.DoEvents();
        Check(!bar.IsHandleCreated && (bool)Get("_embedHandleLost")!,
            "WM_DESTROY after taskbar-lost detach still flags _embedHandleLost instead of stranding the bar.");
        watchdogTick.Invoke(bar, []);
        Check(bar.IsHandleCreated && TaskbarEmbedding.IsAlive(bar.Handle)
            && bar.TaskbarEmbedStatus == "fallback:explorer-restarted",
            "Watchdog rebuilds a fresh handle after taskbar-lost + WM_DESTROY.");

        // 3. Even if _embedHandleLost was never flagged, a lost handle while visible is still rebuilt by watchdog and TaskbarCreated.
        _ = DestroyWindowNative(bar.Handle);
        Application.DoEvents();
        Set("_embedHandleLost", false);
        Check(!bar.IsHandleCreated, "Handle is absent before fallback watchdog recovery.");
        watchdogTick.Invoke(bar, []);
        Check(bar.IsHandleCreated && TaskbarEmbedding.IsAlive(bar.Handle),
            "Watchdog detects !IsHandleCreated even without _embedHandleLost.");

        _ = DestroyWindowNative(bar.Handle);
        Application.DoEvents();
        Set("_embedHandleLost", false);
        onRecreated.Invoke(bar, []);
        Check(bar.IsHandleCreated && TaskbarEmbedding.IsAlive(bar.Handle),
            "OnTaskbarRecreated immediately rebuilds a lost handle.");

        // 4. Hidden-to-tray bars stay handle-less until restored from tray, then rebuild cleanly.
        bar.HideToTray();
        _ = DestroyWindowNative(bar.Handle);
        Application.DoEvents();
        Set("_embedHandleLost", false);
        watchdogTick.Invoke(bar, []);
        Check(!bar.IsHandleCreated, "Watchdog does not recreate handles while hidden to tray.");
        bar.RestoreFromTray();
        Check(bar.IsHandleCreated && TaskbarEmbedding.IsAlive(bar.Handle),
            "RestoreFromTray rebuilds a lost handle immediately.");

        // 5. OnTaskbarRecreated after a prior detach clears long retry backoff and schedules a topology refresh.
        var topology = new DisplayTopologySnapshot("fixture", "local", [new DisplayTopologyScreen("fixture", "mon-1", true, screen, screen)]);
        using var liveBar = new BarForm(new AppSettings { TaskbarDocked = true, EmbedInTaskbar = false, EnableAnimations = false },
            QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: false, topologyCapture: () => topology)
            { Location = new(-29000, -30000), Opacity = 0 };
        liveBar.Show();
        Application.DoEvents();
        typeof(BarForm).GetField("_embedRequested", Instance)!.SetValue(liveBar, true);
        typeof(BarForm).GetField("_taskbarDocked", Instance)!.SetValue(liveBar, true);
        typeof(BarForm).GetField("_embedParent", Instance)!.SetValue(liveBar, (nint)0);
        typeof(BarForm).GetField("_taskbarRowOverlayFor", Instance)!.SetValue(liveBar, (nint)0);
        typeof(BarForm).GetField("_embedHandleLost", Instance)!.SetValue(liveBar, false);
        typeof(BarForm).GetField("_topologyRefreshPending", Instance)!.SetValue(liveBar, false);
        typeof(BarForm).GetField("_embedRetryAfter", Instance)!.SetValue(liveBar, DateTime.UtcNow.AddMinutes(2));
        onRecreated.Invoke(liveBar, []);
        var retryAfter = (DateTime)typeof(BarForm).GetField("_embedRetryAfter", Instance)!.GetValue(liveBar)!;
        var refreshPending = (bool)typeof(BarForm).GetField("_topologyRefreshPending", Instance)!.GetValue(liveBar)!;
        Check(retryAfter <= DateTime.UtcNow.AddSeconds(3) && refreshPending,
            "OnTaskbarRecreated schedules a topology refresh and clears long backoff even after a prior detach.");

        void Set(string field, object value) => typeof(BarForm).GetField(field, Instance)!.SetValue(bar, value);
        object? Get(string field) => typeof(BarForm).GetField(field, Instance)!.GetValue(bar);
        void Place() => typeof(BarForm).GetMethod("ApplyDockedTarget", Instance)!.Invoke(bar, [track, bar.Size, anchor, true]);
    }

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    private static extern nint GetWindowLongPtrNative(nint window, int index);

    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")]
    private static extern nint SetWindowLongPtrNative(nint window, int index, nint value);

    [DllImport("user32.dll", EntryPoint = "DestroyWindow")]
    private static extern bool DestroyWindowNative(nint window);

    private static void Check(bool value, string message) { if (!value) throw new InvalidOperationException(message); }
}
