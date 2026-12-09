using System.Drawing;
using System.Reflection;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Intake;
using ZGSTokenBar.Plugin.Router;

internal static class TaskbarFreshSeatTests
{
    private const BindingFlags Instance = BindingFlags.Instance | BindingFlags.NonPublic;
    private const int ThreeRingDockWidth = 248;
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
            new(RouterPlugin.Id, "Router", RouterModuleTests.Card("idle"), new Dictionary<string, string>()),
            new(IntakeObserverPlugin.Id, "自动分拣", IntakeObserverPlugin.Launcher, new Dictionary<string, string>())]);
        Check(bar.Width == ThreeRingDockWidth && bar.TaskbarFitRingCap is null, "Compact 3-ring dock starts unconstrained.");
        Check(bar.TryAdaptTaskbarRingCap(237) && bar.TaskbarFitRingCap == 2 && bar.Width == 237, "Tight gap shrinks dock to 2 rings.");
        Check(bar.TryAdaptTaskbarRingCap(201) && bar.TaskbarFitRingCap == 1 && bar.Width == 201, "Tighter gap shrinks dock to 1 ring.");
        Check(bar.TryAdaptTaskbarRingCap(169) && bar.TaskbarFitRingCap == 0 && !bar.TaskbarUltraCompact && bar.Width == 169, "Minimal gap folds all rings into +N.");
        Check(bar.TryAdaptTaskbarRingCap(95) && bar.TaskbarUltraCompact && bar.Width == GlassDockLayout.UltraCompactWidth,
            "Narrow gap below the monitor width drops into ultra-compact (+N + tok/s) mode.");
        Check(!bar.TryAdaptTaskbarRingCap(40) && bar.TaskbarUltraCompact && bar.Width == GlassDockLayout.UltraCompactWidth,
            "Falling below ultra-compact width keeps ultra-compact instead of bloating back to overlay.");
        Check(!bar.TryAdaptTaskbarRingCap(177) && bar.TaskbarUltraCompact,
            "Expanding out of ultra-compact obeys 16px hysteresis.");
        Check(bar.TryAdaptTaskbarRingCap(185) && !bar.TaskbarUltraCompact && bar.TaskbarFitRingCap == 0 && bar.Width == 169,
            "Sufficient clearance expands out of ultra-compact back to 0 rings + monitors.");
        Check(!bar.TryAdaptTaskbarRingCap(207) && bar.TaskbarFitRingCap == 0, "Expansion obeys 16px hysteresis.");
        Check(bar.TryAdaptTaskbarRingCap(217) && bar.TaskbarFitRingCap == 1 && bar.Width == 201, "Sufficient clearance expands back one ring.");
        Check(bar.TryAdaptTaskbarRingCap(264) && bar.TaskbarFitRingCap is null && !bar.TaskbarUltraCompact && bar.Width == ThreeRingDockWidth, "Full clearance removes cap cleanly.");
        Check(bar.TryAdaptTaskbarRingCap(201) && bar.TaskbarFitRingCap == 1, "Re-shrinks cleanly.");
        bar.SetGlassExpandedForAcceptance(true);
        var expandedWidth = bar.Width;
        Check(!bar.TryAdaptTaskbarRingCap(169) && bar.Width == expandedWidth, "Explicit +N expansion is never suppressed by gap cap.");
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
            new(IntakeObserverPlugin.Id, "自动分拣", IntakeObserverPlugin.Launcher, new Dictionary<string, string>()),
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
        Check(Get("_overflowMenu") is ContextMenuStrip { Items.Count: 6 } && changes.Count == 2 && bar.ScreenBounds == seat
            && visibilityChanges == 0 && bar.NativeTaskbarParentVerified == !overlay,
            "An unconfirmed layout still offers the six accounts while preserving the original seat.");
        stability.ConfirmLayout(stability.LayoutRevision);
        obstacles = [new Rectangle(seat.Right + 7 * scale, row.Top, tray.Left - seat.Right - 7 * scale, row.Height), tray];
        Sample(Environment.TickCount64);
        ClickChip();
        Place();
        var beside = bar.ScreenBounds;
        Check(bar.Visible && !bar.EmbeddedInTaskbar && beside.Width == expandedSeat.Width && beside.Left == seat.Left
            && beside.Bottom < row.Top && changes.SequenceEqual([true, false, true]),
            "A confirmed tight row opens every ring beside the taskbar without covering Shell controls.");

        stability.OnLayoutChanged(Environment.TickCount64);
        Place();
        Check(bar.Visible && bar.ScreenBounds == beside, "A Shell layout notice keeps the open rings visible beside the taskbar.");
        ClickChip();
        Place();
        Check(bar.Visible && bar.ScreenBounds.Width == seat.Width && bar.ScreenBounds.Bottom < row.Top,
            "Collapse waits beside the taskbar when the return seat cannot yet be verified.");
        stability.ConfirmLayout(stability.LayoutRevision);
        Sample(Environment.TickCount64);
        Place();
        Check(bar.Visible && bar.NativeTaskbarParentVerified == !overlay && bar.ScreenBounds == seat
            && changes.SequenceEqual([true, false, true, false]),
            "Collapse returns to the original confirmed seat without waiting for a new placement preference.");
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

    private static void Check(bool value, string message) { if (!value) throw new InvalidOperationException(message); }
}
