using System.Drawing;
using System.Drawing.Imaging;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.PluginSdk;

internal partial class Program
{
    static void TestTaskbarMonitorSelection()
    {
        var primary = new TaskbarPlacement.PlacementTrack(
            @"\\.\DISPLAY1",
            new Rectangle(0, 0, 1920, 1080),
            true,
            true,
            6,
            1800,
            1000)
        {
            TaskbarBounds = new Rectangle(0, 1032, 1920, 48),
        };
        var secondary = new TaskbarPlacement.PlacementTrack(
            @"\\.\DISPLAY2",
            new Rectangle(1920, 0, 1920, 1080),
            false,
            true,
            1926,
            3720,
            1000)
        {
            TaskbarBounds = new Rectangle(1920, 1032, 1920, 48),
        };
        var left = new TaskbarPlacement.PlacementTrack(
            @"\\.\DISPLAY3",
            new Rectangle(-1920, 0, 1920, 1080),
            false,
            true,
            -1914,
            -456,
            1000)
        {
            TaskbarBounds = new Rectangle(-1920, 1032, 1920, 48),
        };

        Equal(
            @"\\.\DISPLAY2",
            TaskbarPlacement.SelectTrack([primary, secondary], null, new Point(2200, 500)).MonitorName,
            "drag center selects the secondary display");
        Equal(
            @"\\.\DISPLAY2",
            TaskbarPlacement.SelectTrack([primary, secondary], @"\\.\DISPLAY2", new Point(100, 500)).MonitorName,
            "preferred display wins while dragging across monitors");
        Equal(
            @"\\.\DISPLAY1",
            TaskbarPlacement.SelectTrack([primary, secondary], null, null).MonitorName,
            "missing monitor preference falls back to the primary display");
        Equal(
            @"\\.\DISPLAY2",
            TaskbarPlacement.SelectDockTrack([primary, secondary], new Point(2200, 1010), null)?.MonitorName,
            "pointer near the secondary taskbar docks to the secondary display");
        Equal(
            @"\\.\DISPLAY2",
            TaskbarPlacement.SelectDockTrack([primary, secondary], new Point(2200, 1004), null)?.MonitorName,
            "expanded docking edge still catches a near-secondary-taskbar pointer");
        Equal(
            null,
            TaskbarPlacement.SelectDockTrack([primary, secondary], new Point(2200, 980), null),
            "pointer beyond the docking threshold stays floating");
        Equal(
            @"\\.\DISPLAY3",
            TaskbarPlacement.SelectDockTrack([primary, secondary, left], new Point(-1000, 1010), null)?.MonitorName,
            "pointer near a negative-coordinate left taskbar docks to the left display");
        Equal(
            null,
            TaskbarPlacement.SelectDockTrack([primary, secondary, left], new Point(-1000, 980), null),
            "negative-coordinate pointer beyond the left docking threshold stays floating");
        Equal(
            false,
            TaskbarPlacement.CanReuseCachedTracks(
                [primary],
                new Size(400, 40),
                new Size(400, 40),
                @"\\.\DISPLAY2"),
            "cached fallback is refreshed when the persisted monitor is missing");
        Equal(
            true,
            TaskbarPlacement.CanReuseCachedTracks(
                [primary, secondary],
                new Size(400, 40),
                new Size(400, 40),
                @"\\.\DISPLAY2"),
            "complete cached tracks retain the persisted monitor");
        Equal(
            false,
            TaskbarPlacement.CanReuseCachedTracks(
                [primary, secondary],
                new Size(400, 40),
                new Size(600, 60),
                @"\\.\DISPLAY2"),
            "DPI-sized Mini invalidates cached taskbar tracks");
        Equal(
            true,
            BarForm.CanCommitTaskbarDrag("topology-a", "topology-a", false, false, false, false),
            "stable matching topology permits drag commit");
        Equal(
            true,
            BarForm.CanCommitTaskbarDrag("topology-a", "topology-a", false, true, false, false),
            "a non-topology shell refresh does not discard a cross-monitor drag");
        Equal(
            false,
            BarForm.CanCommitTaskbarDrag("topology-a", "topology-a", false, true, true, false),
            "a pending display-topology change blocks a stale drag commit");
        Equal(
            false,
            BarForm.CanCommitTaskbarDrag("topology-a", "topology-a", false, true, false, true),
            "an unconfirmed changed topology candidate blocks drag commit");
        Equal(
            false,
            BarForm.CanCommitTaskbarDrag("topology-a", "topology-b", false, false, false, false),
            "a changed active topology blocks drag commit");
    }

    static void TestTaskbarMiniCollapseAnchor()
    {
        var expanded = new TaskbarPlacement.PlacementTrack(
            @"\\.\DISPLAY1",
            new Rectangle(0, 0, 1920, 1080),
            true,
            true,
            6,
            1000,
            1000);
        var collapsed = expanded with { Maximum = 1220 };
        var anchor = new Point(500, 1000);
        var oldRelativePosition = expanded.RelativePosition(anchor);
        Equal(
            false,
            collapsed.LocationAt(oldRelativePosition).Equals(anchor),
            "reusing the old relative position moves a resized Mini");
        var constrained = collapsed.Constrain(anchor);
        var anchoredRelativePosition = collapsed.RelativePosition(constrained);
        Equal(anchor, collapsed.LocationAt(anchoredRelativePosition), "recommitting the anchor keeps the Mini still");

        var vertical = new TaskbarPlacement.PlacementTrack(
            @"\\.\DISPLAY1",
            new Rectangle(0, 0, 1920, 1080),
            true,
            false,
            6,
            900,
            0);
        var verticalAnchor = new Point(0, 420);
        Equal(verticalAnchor, vertical.Constrain(verticalAnchor), "vertical taskbar keeps the leading anchor");
    }

    static void TestTaskbarVisibleQuotaWindows()
    {
        var reset = DateTimeOffset.Parse("2026-07-20T12:00:00Z");
        QuotaWindow[] windows =
        [
            new("5h", null, null, TimeSpan.FromHours(5)),
            new("1w", 44, reset, TimeSpan.FromDays(7)),
            new("30d", 12, reset, TimeSpan.FromDays(30)),
            new("Fable", 38, reset, TimeSpan.FromDays(7)),
        ];

        var visible = TaskbarMiniLayoutMath.VisibleWindows(windows);
        Equal(3, visible.Count, "Mini keeps a scoped weekly quota alongside core windows");
        Equal("1w", visible[0].Label, "Mini omits the unavailable five-hour placeholder");
        Equal("30d", visible[1].Label, "Mini preserves later available windows");
        Equal("Fable", visible[2].Label, "Mini preserves a third available window");

        var resetOnly = TaskbarMiniLayoutMath.VisibleWindows(
            [new QuotaWindow("1w", null, reset, TimeSpan.FromDays(7))]);
        Equal(1, resetOnly.Count, "Mini keeps partial windows with a reset time");

        var unavailable = TaskbarMiniLayoutMath.VisibleWindows(
            [
                new QuotaWindow("5h", null, null, TimeSpan.FromHours(5)),
                new QuotaWindow("1w", null, null, TimeSpan.FromDays(7)),
            ]);
        Equal(2, unavailable.Count, "Mini keeps both labels when a provider is fully unavailable");
        Equal("5h", unavailable[0].Label, "Mini keeps the unavailable five-hour label");
        Equal("1w", unavailable[1].Label, "Mini keeps the unavailable weekly label");
    }

    static void TestTaskbarCodexAreaIsolation()
    {
        var reset = DateTimeOffset.Parse("2026-08-01T12:00:00Z");
        var codexAccounts = new[]
        {
            new QuotaCard(
                "codex.1",
                ProviderKind.Codex,
                "Codex · 1",
                "pro",
                "#10a37f",
                true,
                [new QuotaWindow("7d", 7, reset, TimeSpan.FromDays(7))]),
            new QuotaCard(
                "codex.2",
                ProviderKind.Codex,
                "Codex · 2",
                "pro",
                "#10a37f",
                false,
                [new QuotaWindow("7d", 17, reset, TimeSpan.FromDays(7))]),
            new QuotaCard(
                "codex.3",
                ProviderKind.Codex,
                "Codex · 3",
                "pro",
                "#10a37f",
                false,
                [new QuotaWindow("7d", 27, reset, TimeSpan.FromDays(7))]),
        };

        using var form = new BarForm(
            new AppSettings(),
            new QuotaSnapshot(codexAccounts, [], reset),
            renderOnly: true,
            renderDpi: 96);
        var codexAreas = form.GetMiniAreaStates()
            .Where(area => area.AreaId.StartsWith(MiniAreaIds.Codex, StringComparison.Ordinal))
            .ToArray();
        Equal(1, codexAreas.Length, "one Codex module is visible in the Mini state directory");
        Equal(false, codexAreas[0].Collapsed, "the Codex module starts expanded");
        Equal(
            true,
            form.SetMiniAreaFromCommand(MiniAreaIds.Codex, true, null),
            "the combined Codex area accepts a collapse command");
        Equal(
            true,
            form.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Codex).Collapsed,
            "the combined Codex module is collapsed");
        Equal(
            false,
            form.SetMiniAreaFromCommand($"{MiniAreaIds.Codex}.2", true, null),
            "the removed second Codex area fails closed");

        using var singleForm = new BarForm(
            new AppSettings(),
            new QuotaSnapshot([codexAccounts[0]], [], reset),
            renderOnly: true,
            renderDpi: 96);
        var singleCodexAreas = singleForm.GetMiniAreaStates()
            .Where(area => area.AreaId.StartsWith(MiniAreaIds.Codex, StringComparison.Ordinal))
            .ToArray();
        Equal(1, singleCodexAreas.Length, "a single Codex account keeps one Mini module");
        Equal(MiniAreaIds.Codex, singleCodexAreas[0].AreaId, "a single Codex module keeps the legacy area id");
        Equal(true, singleForm.SetMiniAreaFromCommand(MiniAreaIds.Codex, true, null), "the legacy Codex area remains command-addressable");
        Equal(false, singleForm.SetMiniAreaFromCommand($"{MiniAreaIds.Codex}.2", true, null), "a missing second Codex area fails closed");
    }

    static void TestTaskbarMiniRenderFaultIsolation()
    {
        var failCodex = true;
        using var form = new BarForm(
            new AppSettings
            {
                EnableAnimations = false,
            },
            FourCodexPoolSnapshot(DateTimeOffset.Parse("2026-08-24T08:00:00Z")),
            renderOnly: true,
            renderDpi: 96,
            renderFaultForAcceptance: areaId =>
                failCodex && string.Equals(areaId, MiniAreaIds.Codex, StringComparison.Ordinal)
                    ? new InvalidOperationException("synthetic render fault")
                    : null);
        form.CreateControl();
        using var bitmap = new Bitmap(
            form.ClientSize.Width,
            form.ClientSize.Height,
            PixelFormat.Format32bppPArgb);

        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        Equal(
            true,
            form.TaskbarRenderFailureAreaIdsForAcceptance.Contains(MiniAreaIds.Codex),
            "a failed module is isolated and recorded without escaping the paint pass");
        Equal(
            false,
            form.SystemUsageBoundsForAcceptance.IsEmpty,
            "a later healthy module still renders and remains interactive");

        failCodex = false;
        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        Equal(
            false,
            form.TaskbarRenderFailureAreaIdsForAcceptance.Contains(MiniAreaIds.Codex),
            "the isolated module automatically rejoins after a later successful paint");
    }

    static void TestTaskbarCompactAiGatewayBalance()
    {
        var now = DateTimeOffset.UtcNow;
        var loadingCard = AiGatewayBalanceService.UnavailableCard(now);
        Equal(
            ProviderKind.AiGateway,
            loadingCard.Provider,
            "AI Gateway loading fallback keeps the DeepSeek provider identity");
        Equal(
            AiGatewayBalanceStatus.Unavailable,
            loadingCard.Balance?.Status,
            "initial AI Gateway card is honestly unavailable until refresh completes");

        var card = new QuotaCard(
            "ai-gateway.balance",
            ProviderKind.AiGateway,
            "AI 网关",
            null,
            "#8b5cf6",
            true,
            [new QuotaWindow("AI", null, null, TimeSpan.Zero)])
        {
            CapturedAt = now,
            IsService = true,
            Balance = new AiGatewayBalance(
                AiGatewayBalanceStatus.Available,
                "CNY",
                42.36m,
                42.36m,
                0m,
                now),
        };
        Equal(TaskbarMiniLayoutMath.ServiceCardWidth, TaskbarMiniLayoutMath.CardWidthFor(card), "AI Gateway uses service width");
        Equal("¥0", AiGatewayBalanceFormatting.CompactAmount(0m), "compact balance keeps a zero balance explicit");
        Equal("¥9.9", AiGatewayBalanceFormatting.CompactAmount(9.94m), "compact balance retains a decimal below ten yuan");
        Equal("¥42", AiGatewayBalanceFormatting.CompactAmount(42.36m), "compact balance rounds to a readable whole yuan");
        Equal("¥1.2K", AiGatewayBalanceFormatting.CompactAmount(1_234m), "compact balance abbreviates thousands");
        Equal("¥1.2M", AiGatewayBalanceFormatting.CompactAmount(1_234_000m), "compact balance abbreviates millions");
        Equal("—", AiGatewayBalanceFormatting.CompactAmount(null), "compact balance keeps an unavailable value explicit");
        Equal(
            "¥42",
            BarForm.CompactPluginValue(new ContributionValue("currency", Text: "CNY", Decimal: 42.36m)),
            "collapsed generic balance cards retain their compact amount");
        Equal(254, TaskbarMiniLayoutMath.ContentWidth([
            TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.ServiceCardWidth, false),
        ]), "service-only Mini includes its area handle");
        Equal(
            184,
            TaskbarMiniLayoutMath.ContentWidth([
                TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.ServiceCardWidth, true),
            ]),
            "collapsed service-only Mini saves the card width");

        using var form = new BarForm(
            new AppSettings(),
            new QuotaSnapshot(
                [card],
                [new ProviderHealth(ProviderKind.AiGateway, true, "current", ProviderHealthCode.Current)],
                now),
            renderOnly: true,
            renderDpi: 96,
            activeProviders: new HashSet<ProviderKind> { ProviderKind.AiGateway });
        Equal(true, form.ClientSize.Width <= GlassDockLayout.Width, "AI Gateway still uses the bounded glass dock");

        using var collapsedForm = new BarForm(
            new AppSettings
            {
                MiniAreaLayouts = new(StringComparer.Ordinal)
                {
                    [MiniAreaIds.AiGateway] = new(true),
                },
            },
            new QuotaSnapshot(
                [card],
                [new ProviderHealth(ProviderKind.AiGateway, true, "current", ProviderHealthCode.Current)],
                now),
            renderOnly: true,
            renderDpi: 96,
            activeProviders: new HashSet<ProviderKind> { ProviderKind.AiGateway });
        Equal(true, collapsedForm.ClientSize.Width <= GlassDockLayout.Width, "collapsed AI Gateway keeps the bounded dock width");
    }

    static void TestTaskbarFullWidthPlacement()
    {
        // Same 4K/200% geometry as a bottom taskbar, including the entire button group.
        var row = new Rectangle(0, 2064, 3840, 96);
        var size = new Size(642, 88);
        var track = new TaskbarPlacement.PlacementTrack("example", new Rectangle(0, 0, 3840, 2160),
            true, true, 6, 2680, row.Y + 4) { TaskbarBounds = row };
        Check(TaskbarPlacement.HasReservedRow(track, new Rectangle(0, 0, 3840, row.Top)),
            "a visible primary taskbar reserves an independent overlay's row");
        Check(!TaskbarPlacement.HasReservedRow(track, track.ScreenBounds),
            "auto-hide must not leave an independent overlay in the desktop working area");
        var tray = new Rectangle(3328, row.Y, 512, row.Height);
        var apps = new Rectangle(1083, row.Y, 1674, row.Height);
        var anchor = new Point(2250, row.Y);
        Check(TaskbarPlacement.TryGetRowLocation(track, size, anchor, [tray, apps], out var inRow),
            "moves the whole bar to the left gap when the right gap is too small");
        var bar = new Rectangle(inRow, size);
        Check(row.Contains(bar) && !bar.IntersectsWith(apps) && !bar.IntersectsWith(tray),
            "the full bar fits without blocking native buttons");
        Equal(435, inRow.X, "nearest legal leading edge includes a gap from the first button");
        Check(TaskbarPlacement.TryGetRowLocation(track, size, anchor, [tray, apps], out var buffered, extraClearance: 48),
            "leave room for buttons to grow without reducing the bar's width");
        Equal(387, buffered.X, "new seats leave extra room next to the task buttons when available");
        Check(TaskbarPlacement.CurrentRowLocationFits(track, size, new Point(350, row.Top + 4), [tray, apps], extraClearance: 48),
            "an existing clear seat away from the preferred coordinate remains safe during a short refresh");
        Check(TaskbarPlacement.CurrentRowLocationFits(track, size, inRow, [tray, apps])
            && !TaskbarPlacement.CurrentRowLocationFits(track, size, inRow, [tray, apps], extraClearance: 48),
            "an exact fit is safe once confirmed, but lacks clearance while the layout changes");
        Check(!TaskbarPlacement.CurrentRowLocationFits(track, size, buffered,
            [tray, new Rectangle(1025, row.Y, 1732, row.Height)]),
            "a new button that uses the available clearance forces a move");

        var crowded = new Rectangle(542, row.Y, 2500, row.Height);
        Check(!TaskbarPlacement.TryGetRowLocation(track, size, anchor, [crowded, tray], out _),
            "no gap is large enough; do not cover controls or shrink the bar");
        Check(!TaskbarPlacement.TryGetRowLocation(track, size, anchor, null, out _),
            "a missing snapshot never grants an in-row position");
        Check(!TaskbarPlacement.TryGetRowLocation(track, new Size(642, 100), anchor, [apps, tray], out _),
            "a smaller taskbar cannot clip a taller bar");
        Check(TaskbarPlacement.TryGetAdjacentLocation(track, size, anchor, out var adjacent),
            "crowded taskbar falls back to the work area");
        Equal(new Point(anchor.X, 1970), adjacent, "the complete bar sits just above the taskbar");

        var left = track with
        {
            Horizontal = false,
            ScreenBounds = new Rectangle(-1920, 0, 1920, 1080),
            TaskbarBounds = new Rectangle(-1920, 0, 48, 1080),
        };
        Check(TaskbarPlacement.TryGetAdjacentLocation(left, new Size(321, 44), new Point(-1920, 240), out adjacent),
            "a left-side bar on a negative-coordinate screen also fits beside its taskbar");
        Equal(new Point(-1866, 240), adjacent, "left-side taskbar fallback stays to its right");
        Check(!TaskbarPlacement.TryGetAdjacentLocation(left, new Size(1921, 44), Point.Empty, out _),
            "a bar wider than its screen is never partially shown over it");
    }

    static void TestTaskbarRowStability()
    {
        var state = new TaskbarRowStability();
        var left = new Rectangle(114, 2068, 642, 88);
        var right = left with { X = 2630 };

        Check(!state.CanReturn(left, 1000), "first verified gap keeps the full bar beside the taskbar");
        Check(!state.CanReturn(left, 1000) && !state.CanReturn(left, 2999),
            "a reused reading or less than two verified seconds cannot return to the row");
        Check(state.CanReturn(left, 3000), "a new matching read after two seconds can return");
        Check(!state.CanReturn(right, 5000), "a different safe position starts a new settling interval");
        Check(!state.CanReturn(right with { Width = 700 }, 7000), "a width change also requires a fresh fit");

        var before = state.LayoutRevision;
        state.OnLayoutChanged(8000);
        Check(state.CanKeepCurrent(sameSize: true, 8120) && !state.CanKeepCurrent(sameSize: false, 8120),
            "a brief recheck can retain an unchanged safe bar, but never an unverified resize");
        state.OnLayoutChanged(8400);
        Check(!state.CanKeepCurrent(sameSize: true, 8500), "a stream of notices cannot extend stale geometry indefinitely");
        Check(!state.ConfirmLayout(before) && state.AwaitingLayout, "an in-flight read from before a layout event is discarded");
        Check(state.ConfirmLayout(state.LayoutRevision) && !state.AwaitingLayout
            && state.CanKeepCurrent(sameSize: true, 8550), "a current read restores the verified position");
        Check(!state.CanReturn(left, 8570) && state.CanReturn(left, 10570),
            "after crowding or an event, the same full-size gap must be reverified");
        var revision = state.LayoutRevision;
        state.ForgetLayout();
        Check(!state.ConfirmLayout(revision) && !state.CanReturn(left, 11000),
            "a changed taskbar cannot inherit a sample or return timing from an old window");

        var notices = new TaskbarRowStability();
        Check(!notices.CanReturn(left, 1000), "The first clear reading starts a fresh return interval.");
        foreach (var at in new long[] { 1500, 2000, 2500, 3000 })
        {
            notices.OnLayoutChanged(at);
            Check(!notices.CanReturn(left, at), "A pending layout notice cannot authorize an attachment.");
            Check(notices.ConfirmLayout(notices.LayoutRevision), "Only the latest layout read confirms this notice.");
            var ready = notices.CanReturn(left, at + 100);
            Check(ready == (at >= 3000), "Fresh matching gap readings must eventually permit re-entry despite unrelated layout notices.");
        }
    }

    static void TestTaskbarEmbeddingWithFakeTaskbar()
    {
        // A cross-thread top-level window stands in for Shell_TrayWnd, so the embed path (SetParent,
        // client-space placement, detach, and the parent vanishing like an Explorer restart) is
        // exercised without touching the real taskbar.
        using var ready = new ManualResetEventSlim();
        System.Windows.Forms.Form? fakeTaskbar = null;
        var thread = new Thread(() =>
        {
            fakeTaskbar = new System.Windows.Forms.Form
            {
                FormBorderStyle = System.Windows.Forms.FormBorderStyle.None,
                ShowInTaskbar = false,
                StartPosition = System.Windows.Forms.FormStartPosition.Manual,
                Location = new Point(40, 60),
                Size = new Size(600, 48),
                Opacity = .01,
            };
            fakeTaskbar.Shown += (_, _) => ready.Set();
            System.Windows.Forms.Application.Run(fakeTaskbar);
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.IsBackground = true;
        thread.Start();
        Check(ready.Wait(TimeSpan.FromSeconds(10)), "fake taskbar starts");
        var parent = (nint)fakeTaskbar!.Invoke(() => fakeTaskbar.Handle);
        using var child = new System.Windows.Forms.Form
        {
            FormBorderStyle = System.Windows.Forms.FormBorderStyle.None,
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new Point(10, 10),
            Size = new Size(120, 30),
            Opacity = .01,
            TopMost = true,
        };
        child.Show();
        System.Windows.Forms.Application.DoEvents();
        Check(TaskbarPlacement.ShowAt(child.Handle, new Point(10, 10), child.Size), "overlay is placed through the production topmost path");
        Check(TaskbarEmbedding.IsTopmost(child.Handle), "overlay starts natively topmost before embedding");
        var original = TaskbarEmbedding.Attach(child.Handle, parent, out var failure);
        Check(original is not null, "attach succeeds against a responsive parent: " + failure);
        Check(TaskbarEmbedding.ParentOf(child.Handle) == parent && TaskbarEmbedding.IsChild(child.Handle), "child is re-parented with WS_CHILD");
        Check(TaskbarPlacement.ShowAt(child.Handle, new Point(140, 69), child.Size), "embedded placement accepts screen coordinates");
        System.Windows.Forms.Application.DoEvents();
        var screen = child.PointToScreen(Point.Empty);
        Check(screen == new Point(140, 69), $"embedded child lands at the requested screen point (got {screen})");
        TaskbarEmbedding.Detach(child.Handle, original!.Value);
        Check(!TaskbarEmbedding.IsChild(child.Handle) && TaskbarEmbedding.ParentOf(child.Handle) != parent, "detach restores a top-level window");
        Check(TaskbarEmbedding.TryGetScreenBounds(child.Handle, out var detachedBounds)
            && detachedBounds.Location == screen, "detach preserves screen coordinates at a nonzero taskbar origin");
        Check(TaskbarEmbedding.IsTopmost(child.Handle), "detach restores native topmost state immediately");

        original = TaskbarEmbedding.Attach(child.Handle, parent, out failure);
        Check(original is not null, "attach before the WinForms style reset succeeds: " + failure);
        Check(TaskbarPlacement.ShowAt(child.Handle, new Point(160, 72), child.Size), "style-reset fixture is placed");
        System.Windows.Forms.Application.DoEvents();
        // WinForms can regenerate its top-level style while SetParent still points at Explorer.
        // This recreates the live failure without touching Explorer or injecting pointer input.
        var style = NativeWindowMethods.GetWindowLongPtr(child.Handle, -16).ToInt64();
        _ = NativeWindowMethods.SetWindowLongPtr(child.Handle, -16, (nint)(style & ~0x40000000L));
        Check(!TaskbarEmbedding.IsChild(child.Handle) && TaskbarEmbedding.ParentOf(child.Handle) == parent,
            "style reset leaves a stale native parent even without WS_CHILD");
        Check(TaskbarEmbedding.TryGetScreenBounds(child.Handle, out var beforeDetach), "stale-parent bounds are available");
        TaskbarEmbedding.Detach(child.Handle, original!.Value);
        Check(TaskbarEmbedding.ParentOf(child.Handle) != parent, "detach clears a stale parent when WS_CHILD is already absent");
        Check(TaskbarEmbedding.TryGetScreenBounds(child.Handle, out detachedBounds)
            && detachedBounds == beforeDetach, "stale-parent recovery preserves screen bounds");
        Check(child.Visible && TaskbarEmbedding.IsTopmost(child.Handle), "stale-parent recovery keeps the overlay visible and topmost");

        _ = NativeWindowMethods.SetWindowPos(child.Handle, new nint(-2), 0, 0, 0, 0, 0x0013);
        Check(!TaskbarEmbedding.IsTopmost(child.Handle), "drag fixture starts below topmost windows");
        Check(TaskbarPlacement.MoveAt(child.Handle, new Point(180, 76), child.Size), "overlay drag placement succeeds");
        Check(TaskbarEmbedding.IsTopmost(child.Handle), "dragging reasserts native topmost state");

        using (var layered = new System.Windows.Forms.Form
        {
            FormBorderStyle = System.Windows.Forms.FormBorderStyle.None,
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new Point(20, 20),
            Size = new Size(64, 32),
            TopMost = true,
        })
        using (var bitmap = new Bitmap(64, 32, System.Drawing.Imaging.PixelFormat.Format32bppArgb))
        {
            _ = layered.Handle;
            var initialExStyle = NativeWindowMethods.GetWindowLongPtr(layered.Handle, -20).ToInt64();
            _ = NativeWindowMethods.SetWindowLongPtr(layered.Handle, -20, (nint)(initialExStyle | LayeredWindow.ExStyle));
            layered.Show();
            System.Windows.Forms.Application.DoEvents();
            Check(LayeredWindow.Update(layered.Handle, bitmap), "top-level layered frame update succeeds");

            var layeredOriginal = TaskbarEmbedding.Attach(layered.Handle, parent, out var layeredFailure);
            Check(layeredOriginal is not null, "layered attach succeeds: " + layeredFailure);
            Check(TaskbarPlacement.ShowAt(layered.Handle, new Point(150, 70), layered.Size), "layered embedded placement succeeds");
            Check(LayeredWindow.Update(layered.Handle, bitmap, resetStyle: true), "layered update with resetStyle succeeds after attach");
            Check((NativeWindowMethods.GetWindowLongPtr(layered.Handle, -20).ToInt64() & LayeredWindow.ExStyle) == LayeredWindow.ExStyle,
                "layered ExStyle is preserved after embedded resetStyle update");

            TaskbarEmbedding.Detach(layered.Handle, layeredOriginal!.Value);
            Check(LayeredWindow.Update(layered.Handle, bitmap, resetStyle: true), "layered update with resetStyle succeeds after detach");
            Check((NativeWindowMethods.GetWindowLongPtr(layered.Handle, -20).ToInt64() & LayeredWindow.ExStyle) == LayeredWindow.ExStyle,
                "layered ExStyle is preserved after detached resetStyle update");
        }

        original = TaskbarEmbedding.Attach(child.Handle, parent, out failure);
        Check(original is not null, "re-attach succeeds: " + failure);
        var childHandle = child.Handle;
        // Destroying a cross-thread parent sends WM_DESTROY to this thread's child, so keep pumping
        // here instead of blocking in Invoke (that would deadlock exactly like a hung bar would).
        fakeTaskbar.BeginInvoke(() => fakeTaskbar.Close());
        var exitDeadline = DateTime.UtcNow.AddSeconds(10);
        while (!thread.Join(10) && DateTime.UtcNow < exitDeadline) System.Windows.Forms.Application.DoEvents();
        Check(!thread.IsAlive, "fake taskbar exits");
        System.Windows.Forms.Application.DoEvents();
        Check(!child.IsHandleCreated || !TaskbarEmbedding.IsAlive(childHandle), "losing the parent destroys the embedded window like an Explorer restart");
        child.Visible = false;
        child.Visible = true;
        System.Windows.Forms.Application.DoEvents();
        Check(child.IsHandleCreated && !TaskbarEmbedding.IsChild(child.Handle), "the window is rebuilt as a top-level overlay after the parent is gone");
        Check(TaskbarEmbedding.Attach(child.Handle, parent, out failure) is null && failure == "taskbar-missing", "attaching to a dead taskbar falls back");
    }

    static void TestGrokPlanFromSettingsCache()
    {
        var root = Path.Combine(Path.GetTempPath(), "zgs-grok-plan-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            var auth = Path.Combine(root, "auth.json");
            File.WriteAllText(auth, """{"key":"test-secret","auth_mode":"OIDC","email":"a@example.com"}""");
            var accounts = UsageAccountDirectory.ReadGrokAuth(auth);
            Check(accounts.Count == 1 && !accounts[0].Fields.TryGetValue("plan", out _), "auth_mode is not reported as a plan");
            var cache = Path.Combine(root, "settings_cache.json");
            var payload = System.Text.Json.JsonSerializer.Serialize("""{"fetched_at":"x","settings":{"subscription_tier":null,"subscription_tier_display":"SuperGrok Heavy"}}""");
            File.WriteAllText(cache, "{\"payload\":" + payload + ",\"signature\":[1,2]}");
            Check(UsageAccountDirectory.ReadGrokPlan(cache) == "SuperGrok Heavy", "plan display name is read from the signed settings payload");
            File.WriteAllText(cache, "{\"payload\":\"{\\\"settings\\\":{\\\"subscription_tier_display\\\":null}}\"}");
            Check(UsageAccountDirectory.ReadGrokPlan(cache) is null, "a missing plan hides the pill");
            File.WriteAllText(cache, "not json");
            Check(UsageAccountDirectory.ReadGrokPlan(cache) is null, "a corrupt cache is ignored");
            Check(UsageAccountDirectory.ReadGrokPlan(Path.Combine(root, "missing.json")) is null, "a missing cache is ignored");
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }

    static void TestGrokExpiredSessionIsRenewed()
    {
        var root = Path.Combine(Path.GetTempPath(), "zgs-grok-refresh-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            var auth = Path.Combine(root, "auth.json");
            File.WriteAllText(auth, """
                {"https://auth.x.ai::client-1":{"key":"old-access","auth_mode":"oidc","email":"a@example.com",
                 "team_id":"team-9","refresh_token":"old-refresh","expires_at":"2020-01-01T00:00:00.0000000Z",
                 "oidc_issuer":"https://auth.x.ai","oidc_client_id":"client-1"}}
                """);
            var accounts = UsageAccountDirectory.ReadGrokAuth(auth);
            Check(accounts.Count == 1 && accounts[0].Secret is null && accounts[0].UnavailableReason == "credential_expired",
                "an expired access token is not used as-is");
            Check(accounts[0].Fields.TryGetValue("auth_path", out var path) && path == auth
                && accounts[0].Fields.TryGetValue("auth_entry", out var entryValue) && entryValue == "https://auth.x.ai::client-1",
                "an expired OIDC sign-in with a refresh token is marked renewable");
            Check(!accounts[0].Fields.Values.Any(value => value.Contains("refresh", StringComparison.Ordinal) && value != auth),
                "the refresh token never leaves the file");

            var entry = accounts[0].Fields.GetValueOrDefault("auth_entry") ?? "";
            var transport = new GrokRefreshTransport("""{"access_token":"new-access","refresh_token":"new-refresh","expires_in":21600,"token_type":"Bearer"}""");
            var now = DateTimeOffset.Parse("2026-11-11T10:00:00Z", System.Globalization.CultureInfo.InvariantCulture);
            var renewed = GrokTokenRefresher.RefreshAsync(auth, entry, transport, now, CancellationToken.None).GetAwaiter().GetResult();
            Check(renewed == "new-access", "the refresh grant returns the new access token");
            Check(transport.Requests.Count == 1
                && transport.Requests[0].Method == "POST"
                && transport.Requests[0].Url == GrokTokenRefresher.TokenEndpoint
                && transport.Requests[0].ContentType == "application/x-www-form-urlencoded"
                && transport.Requests[0].Body == "grant_type=refresh_token&refresh_token=old-refresh&client_id=client-1",
                "the CLI's own OIDC refresh grant is sent to the recorded issuer");
            Check(UsageEndpoints.IsAllowed("POST", GrokTokenRefresher.TokenEndpoint)
                && !UsageEndpoints.IsAllowed("GET", GrokTokenRefresher.TokenEndpoint)
                && !UsageEndpoints.IsAllowed("POST", new Uri("https://auth.x.ai/other")),
                "only the token endpoint is allowed");

            using (var written = System.Text.Json.JsonDocument.Parse(File.ReadAllText(auth)))
            {
                var node = written.RootElement.GetProperty("https://auth.x.ai::client-1");
                Check(node.GetProperty("key").GetString() == "new-access"
                    && node.GetProperty("refresh_token").GetString() == "new-refresh"
                    && node.GetProperty("expires_at").GetString() == "2026-11-11T16:00:00.0000000Z"
                    && node.GetProperty("team_id").GetString() == "team-9"
                    && node.GetProperty("email").GetString() == "a@example.com",
                    "the renewed session is written back for the CLI with every other field kept");
            }

            var second = GrokTokenRefresher.RefreshAsync(auth, entry, transport, now, CancellationToken.None).GetAwaiter().GetResult();
            Check(second == "new-access" && transport.Requests.Count == 1, "a still-valid session is reused without another grant");

            var rejected = new GrokRefreshTransport(null, 400);
            File.WriteAllText(auth, """{"x":{"key":"a","refresh_token":"r","expires_at":"2020-01-01T00:00:00Z","oidc_issuer":"https://auth.x.ai","oidc_client_id":"c"}}""");
            var before = File.ReadAllText(auth);
            Check(GrokTokenRefresher.RefreshAsync(auth, "x", rejected, now, CancellationToken.None).GetAwaiter().GetResult() is null
                && File.ReadAllText(auth) == before, "a rejected refresh leaves the CLI file untouched");
            Check(GrokTokenRefresher.RefreshAsync(auth, "x", rejected, now, CancellationToken.None).GetAwaiter().GetResult() is null
                && rejected.Requests.Count == 1, "a rejected refresh token is not retried until the CLI rewrites its file");
            File.WriteAllText(auth, """{"x":{"key":"a","refresh_token":"r","expires_at":"2020-01-01T00:00:00Z","oidc_issuer":"https://evil.example","oidc_client_id":"c"}}""");
            Check(!UsageAccountDirectory.ReadGrokAuth(auth)[0].Fields.ContainsKey("auth_path"), "a foreign issuer is never refreshed");
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }


    static void TestSharedUiKitGeometry()
    {
        using (var square = UiPaint.RoundedPath(new RectangleF(0, 0, 20, 10), 0))
            Check(square.PointCount == 4, "a zero radius is a plain rectangle");
        using (var pill = UiPaint.RoundedPath(new RectangleF(0, 0, 40, 10), 50))
        {
            var b = pill.GetBounds();
            Check(Math.Abs(b.Width - 40) < .01 && Math.Abs(b.Height - 10) < .01, "an oversized radius is clamped to the bounds");
        }
        using (var small = UiPaint.RoundedPath(new Rectangle(0, 0, 30, 12), 0))
            Check(small.GetBounds().Width >= 29, "int variant keeps its minimum corner");
        Check(RouterVisualPalette.State("failed") == UiTokens.State("failed"), "Router state colours come from the shared tokens");
        Check(new RouterVisualPalette(Color.Black).Surface == UiTokens.Surface(Color.Black), "Router surfaces come from the shared tokens");
        using var bitmap = new Bitmap(40, 40);
        using var g = Graphics.FromImage(bitmap);
        UiPaint.Ring(g, new RectangleF(4, 4, 30, 30), .5, Color.White, Color.Gray, 3f);
        UiPaint.Ring(g, new RectangleF(4, 4, 30, 30), null, Color.White, Color.Gray, 3f);
        UiPaint.Ring(g, new RectangleF(4, 4, 30, 30), 1.5, Color.White, Color.Gray, 3f);
        Check(bitmap.GetPixel(19, 4).A > 0, "the ring paints its track");
        using (var half = new Bitmap(40, 40))
        using (var hg = Graphics.FromImage(half))
        {
            hg.Clear(Color.Black);
            hg.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.None;
            // 50% remaining: used occupies 12→6, remaining occupies 6→12 (the left side).
            UiPaint.Ring(hg, new RectangleF(4, 4, 30, 30), .5, Color.White, Color.FromArgb(40, 40, 40), 3f);
            var left = half.GetPixel(4, 19);
            var right = half.GetPixel(33, 19);
            Check(left.R > 200 && right.R < 120, $"50% remaining sits on the left after clockwise use ({left} vs {right})");
        }
    }

    static void TestPopoverOwnerNeverCyclic()
    {
        using var popover = new System.Windows.Forms.Form { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new Point(-4000, -4000), Size = new Size(40, 40) };
        using var flyout = new System.Windows.Forms.Form { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new Point(-4000, -4000), Size = new Size(40, 40) };
        popover.Show();
        flyout.Show(popover);
        popover.Hide();
        // The crash: re-showing a popover with a window it owns as the owner.
        var threw = false;
        try { popover.Show(flyout); } catch (ArgumentException) { threw = true; }
        Check(threw, "WinForms rejects a window owned by the form as its owner (the reported crash)");
        if (popover.Visible) popover.Hide();
        Check(PopoverShow.SafeOwner(popover, flyout) == PopoverOwnerWindow.Instance, "an owned window is never used as the owner");
        Check(PopoverShow.SafeOwner(popover, popover) == PopoverOwnerWindow.Instance, "a form never owns itself");
        Check(PopoverShow.SafeOwner(popover, null) == PopoverOwnerWindow.Instance, "no owner means the hidden popover owner, not the active window");
        popover.ShowPopover(flyout);
        Check(popover.Visible && popover.Owner is null, "the popover still shows, owned by the hidden owner");
        popover.Hide();
        Check(BarForm.PopoverOwnerFor(null) == PopoverOwnerWindow.Instance, "embedded or ownerless popovers get the hidden owner");
        var diagnostics = Directory.CreateTempSubdirectory("zgs-errors-");
        var log = Path.Combine(diagnostics.FullName, "errors.log");
        var monitorLog = Path.Combine(diagnostics.FullName, "monitor-reads.jsonl");
        var previous = AppDiagnostics.LogPath;
        AppDiagnostics.LogPath = log;
        try
        {
            AppDiagnostics.Record("test", new InvalidOperationException("boom"));
            Check(File.ReadAllText(log).Contains("[test] System.InvalidOperationException: boom", StringComparison.Ordinal), "faults are logged instead of shown");
            var reason = AppDiagnostics.MonitorFailureCode(new OperationCanceledException("a raw exception message"));
            AppDiagnostics.RecordMonitorFailure("router", "queue", "all", reason);
            AppDiagnostics.RecordMonitorFailure("router", "queue", "all", reason);
            using var monitorEntry = JsonDocument.Parse(File.ReadLines(monitorLog).Single());
            Check(monitorEntry.RootElement.GetProperty("code").GetString() == "timeout"
                && monitorEntry.RootElement.GetProperty("operation").GetString() == "queue"
                && !monitorEntry.RootElement.GetRawText().Contains("raw exception", StringComparison.Ordinal),
                "Monitor read failures are bounded, structured, and omit raw exceptions");
        }
        finally
        {
            AppDiagnostics.LogPath = previous;
            File.Delete(log);
            File.Delete(monitorLog);
            diagnostics.Delete();
        }
    }

    static void TestLocalProviderSourcesAutoDetected()
    {
        var root = Path.Combine(Path.GetTempPath(), "zgs-providers-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            var agy = Path.Combine(root, "antigravity-oauth-token");
            File.WriteAllText(agy, """{"token":{"access_token":"ya29.test","token_type":"Bearer","refresh_token":"r","expiry":"2020-01-01T00:00:00Z"},"auth_method":"consumer"}""");
            var expired = UsageAccountDirectory.ReadAntigravityToken(agy);
            Check(expired is { Secret: null, UnavailableReason: "credential_expired" }, "agy's nested token file is found and an expired token is not sent");
            File.WriteAllText(agy, """{"token":{"access_token":"ya29.test","expiry":"2999-01-01T00:00:00Z"}}""");
            Check(UsageAccountDirectory.ReadAntigravityToken(agy)?.Secret == "ya29.test", "a live agy token is used");
            File.WriteAllText(agy, """{"access_token":"ya29.flat"}""");
            Check(UsageAccountDirectory.ReadAntigravityToken(agy)?.Secret == "ya29.flat", "the older flat agy layout still works");

            var appData = Path.Combine(root, "AppData");
            Directory.CreateDirectory(Path.Combine(appData, "Antigravity"));
            var agyPaths = new UsagePaths(root, appData, root);
            var appStorage = Path.Combine(appData, "Antigravity", "app_storage.json");
            Check(UsageAccountDirectory.AntigravitySignedInAccount(agyPaths) is null, "no Antigravity app storage means no account name");
            File.WriteAllText(appStorage, """{"agy.onboarding.lastLoginUsername":"\"someone@example.com\"","other":"x"}""");
            Check(UsageAccountDirectory.AntigravitySignedInAccount(agyPaths) == "someone@example.com", "agy's remembered sign-in is read (JSON-encoded value)");
            File.WriteAllText(appStorage, """{"agy.onboarding.lastLoginUsername":"plain@example.com"}""");
            Check(UsageAccountDirectory.AntigravitySignedInAccount(agyPaths) == "plain@example.com", "agy's remembered sign-in is read (plain value)");
            File.WriteAllText(agy, """{"access_token":"ya29.flat"}""");
            Check(UsageAccountDirectory.ReadAntigravityToken(agy, "plain@example.com")?.Label == "plain@example.com", "the token credential carries the agy account");
            var definition = UsageProviderRegistry.All.First(provider => provider.Definition.Id == UsageProviderIds.Antigravity).Definition;
            var cliBoard = UsageCliFallback.Replace(new UsageBoard([]), definition,
                new UsageParseResult([new UsageWindow("w", "Argon · 7d", 20, null, TimeSpan.FromDays(7))], null, [], null, null),
                "agy-cli", DateTimeOffset.UtcNow, UsageAccountDirectory.AntigravitySignedInAccount(agyPaths));
            Check(cliBoard.Providers.Single().Accounts.Single() is { AccountId: "agy-cli", Label: "plain@example.com" }, "the agy CLI reading is labelled with the signed-in account");
            var (agyCard, _) = BarForm.UsageQuotaCard(cliBoard.Providers.Single(), cliBoard.Providers.Single().Accounts.Single(), "Antigravity")!.Value;
            Check(agyCard.AccountHint == CodexAccountFormatting.MaskEmail("plain@example.com"), "the Antigravity hover shows the masked account like Codex and Grok");
            File.WriteAllText(appStorage, """{"agy.onboarding.lastLoginUsername":""}""");
            Check(UsageAccountDirectory.AntigravitySignedInAccount(agyPaths) is null, "an empty remembered sign-in is ignored");

            var opencode = Path.Combine(root, "auth.json");
            File.WriteAllText(opencode, """{"openai":{"type":"oauth","access":"x"},"github-copilot":{"type":"oauth","refresh":"gho_abc","access":"gho_abc","expires":0}}""");
            Check(UsageAccountDirectory.ReadOpenCodeCopilot(opencode) is { Secret: "gho_abc", SourceKind: "opencode-copilot" }, "OpenCode's Copilot sign-in is reused for Copilot usage");
            File.WriteAllText(opencode, """{"github-copilot":{"type":"oauth","access":"tid=short-lived"}}""");
            Check(UsageAccountDirectory.ReadOpenCodeCopilot(opencode) is null, "a short-lived Copilot API token is not mistaken for a GitHub token");

            var usage = "Gemini Models\tWeekly Limit Remaining\t100%\t2026-11-16T15:46:23Z\n"
                + "Gemini Models\tFive Hour Limit Remaining\t100%\t2026-11-11T15:29:13Z\n"
                + "Claude and GPT models\tWeekly Limit Remaining\t4%\t2026-11-16T15:42:01Z\n"
                + "Claude and GPT models\tFive Hour Limit Remaining\t100%\t2026-11-11T15:29:13Z\n"
                + "Gemini 4 Argon\tGemini 4 Argon Weekly Limit\t100%\t2026-11-16T15:41:46Z\n";
            var parsed = UsageParsers.ParseAntigravity(usage);
            Check(parsed is not null && parsed.Windows.Count == 5, "agy weekly and five-hour rows are all read");
            // agy's numbers are "remaining"; the parser stores used = 100 - remaining, never inverted.
            Check(string.Join("|", parsed!.Windows.Select(window => window.Label))
                    == "Gemini · 7d|Gemini · 5h|Argon · 7d|Claude/GPT · 7d|Claude/GPT · 5h"
                && parsed.Windows.Single(window => window.Label == "Claude/GPT · 7d").UsedPercent is { } claudeUsed && Math.Abs(claudeUsed - 96) < .01
                && parsed.Windows.Single(window => window.Label == "Claude/GPT · 7d").ResetsAt == DateTimeOffset.Parse("2026-11-16T15:42:01Z")
                && parsed.Windows.Single(window => window.Label == "Gemini · 5h").Duration == TimeSpan.FromHours(5),
                "the most usable model group leads, the binding window leads each group, every window keeps its reset");
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }

    static void TestGlassDockStableSlots()
    {
        Check(GlassDockPainter.FixedRateText(null) == "—" && GlassDockPainter.FixedRateText(0) == "0.0"
            && GlassDockPainter.FixedRateText(8.44) == "8.4" && GlassDockPainter.FixedRateText(106.25) == "106.3"
            && GlassDockPainter.FixedRateText(1234) == "1.2K" && GlassDockPainter.FixedRateText(999.99) == "1.0K",
            "rate text always carries one fixed decimal");
        using var bitmap = new Bitmap(80, 40);
        using var graphics = Graphics.FromImage(bitmap);
        using var font = new Font("Segoe UI", GlassDockPainter.RateFontSize, FontStyle.Bold, GraphicsUnit.Pixel);
        using var unitFont = new Font("Segoe UI", GlassDockPainter.RateUnitSize, FontStyle.Regular, GraphicsUnit.Pixel);
        var box = GlassDockPainter.RateNumberBox(graphics, GlassDockLayout.RateBounds, font);
        var readout = GlassDockPainter.RateReadoutBoxes(graphics, GlassDockLayout.RateBounds, font, unitFont);
        var bars = GlassDockLayout.BarsBounds;
        var rateSlot = GlassDockLayout.RateBounds;
        Check(rateSlot.Y == bars.Y && rateSlot.Height == bars.Height && rateSlot.Left >= bars.Right,
            "the tok/s slot shares the system rows and sits to their right");
        Check(GlassDockLayout.RateWidth <= 40
            && readout.Unit.Top >= readout.Number.Top + readout.Number.Height * .5f
            && readout.Number.Left >= rateSlot.Left - .5f && readout.Unit.Right <= rateSlot.Right + .5f,
            "tok/s stays under the number inside the narrow rate column");
        var numberMid = readout.Number.Top + readout.Number.Height / 2f;
        Check(Math.Abs(numberMid - (bars.Top + bars.Height / 2f)) < 1f,
            "the rate number is centred on the system rows");
        foreach (var value in new double?[] { null, 0, 8.4, 106.2, 888.8, 1234, 88_800 })
        {
            var width = graphics.MeasureString(GlassDockPainter.FixedRateText(value), font, PointF.Empty, StringFormat.GenericTypographic).Width;
            Check(width <= box.Width + .5f && Math.Abs(box.Width - readout.Number.Width) < .1f, $"rate {value} fits the fixed number box");
        }
        // Router icon must not move with the queue count: the count is the ring-style chip on the
        // icon's lower-left, so compare the icon's upper part (above the chip) across counts.
        byte[] Router(long queued, string state, bool chipArea = false)
        {
            using var image = new Bitmap(52, 52);
            using var g = Graphics.FromImage(image);
            g.Clear(Color.Black);
            g.ScaleTransform(2, 2);
            using var badge = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
            RouterCardRenderer.Draw(g, new RectangleF(0, 0, 26, 26), RouterModuleTests.Card(state, queued), badge, collapsed: true);
            using var left = image.Clone(chipArea ? new Rectangle(0, 30, 52, 22) : new Rectangle(0, 0, 52, 22), image.PixelFormat);
            using var stream = new MemoryStream();
            left.Save(stream, ImageFormat.Png);
            return stream.ToArray();
        }
        foreach (var state in new[] { "running", "idle", "waiting" })
        {
            Check(Router(0, state).SequenceEqual(Router(3, state)) && Router(3, state).SequenceEqual(Router(42, state)),
                $"router {state} icon stays put whether or not tasks are queued");
            Check(!Router(0, state, chipArea: true).SequenceEqual(Router(3, state, chipArea: true)),
                $"router {state} queue count shows as the lower-left chip");
        }
    }

    static void TestTaskbarMiniPopoverPlacement()
    {
        var body = new Size(
            QuotaPopoverForm.LogicalBodyWidth * 2,
            QuotaPopoverForm.LogicalBodyHeight * 2);
        var bottom = TaskbarMiniPopoverMath.Place(
            new Rectangle(800, 1040, 200, 40),
            body,
            16,
            6,
            new Rectangle(0, 0, 1920, 1040));
        Equal(PopoverTailSide.Bottom, bottom.TailSide, "bottom taskbar bubble points down");
        Equal(new Point(660, 730), bottom.Location, "bottom taskbar bubble opens above its capsule");
        var pinned = new Rectangle(bottom.Location, bottom.WindowSize);
        var shifted = TaskbarMiniPopoverMath.Place(new Rectangle(864, 1040, 200, 40), body, 16, 6,
            new Rectangle(0, 0, 1920, 1040), pinned);
        Equal(bottom.Location, shifted.Location, "a 64px counter shift retains the pinned panel");
        Equal(bottom.TailOffset + 64, shifted.TailOffset, "the pointer follows the moving counter");
        var distant = new Rectangle(1400, 1040, 200, 40);
        var area = new Rectangle(0, 0, 1920, 1040);
        Equal(TaskbarMiniPopoverMath.Place(distant, body, 16, 6, area),
            TaskbarMiniPopoverMath.Place(distant, body, 16, 6, area, pinned), "a distant anchor resumes normal placement");
        Equal(new Size(480, 304), bottom.WindowSize, "bottom taskbar bubble includes tail height");

        var top = TaskbarMiniPopoverMath.Place(
            new Rectangle(800, 0, 200, 40),
            body,
            16,
            6,
            new Rectangle(0, 40, 1920, 1040));
        Equal(PopoverTailSide.Top, top.TailSide, "top taskbar bubble points up");
        Equal(new Point(660, 46), top.Location, "top taskbar bubble opens below its capsule");

        var left = TaskbarMiniPopoverMath.Place(
            new Rectangle(0, 400, 80, 200),
            body,
            16,
            6,
            new Rectangle(80, 0, 1840, 1080));
        Equal(PopoverTailSide.Left, left.TailSide, "left taskbar bubble points left");
        Equal(new Point(86, 356), left.Location, "left taskbar bubble opens inside the work area");
        var movedDown = TaskbarMiniPopoverMath.Place(new Rectangle(0, 464, 80, 200), body, 16, 6,
            new Rectangle(80, 0, 1840, 1080), new Rectangle(left.Location, left.WindowSize));
        Equal(left.Location, movedDown.Location, "side taskbar retains a pinned panel");
        Equal(left.TailOffset + 64, movedDown.TailOffset, "a side pointer follows vertical changes");

        var right = TaskbarMiniPopoverMath.Place(
            new Rectangle(1840, 400, 80, 200),
            body,
            16,
            6,
            new Rectangle(0, 0, 1840, 1080));
        Equal(PopoverTailSide.Right, right.TailSide, "right taskbar bubble points right");
        Equal(new Point(1338, 356), right.Location, "right taskbar bubble opens inside the work area");

        var leftEdge = TaskbarMiniPopoverMath.Place(
            new Rectangle(0, 1040, 100, 40),
            body,
            16,
            6,
            new Rectangle(0, 0, 1920, 1040));
        Equal(0, leftEdge.Location.X, "bottom taskbar bubble clamps to the screen edge");
        Equal(50, leftEdge.TailOffset, "edge-clamped tail still points to its capsule");
    }

    static void TestQuotaRemainingColorGradient()
    {
        Equal(Color.FromArgb(251, 113, 133), QuotaColorScale.ForRemaining(0), "empty quota is red");
        Equal(Color.FromArgb(251, 191, 36), QuotaColorScale.ForRemaining(50), "half quota is amber");
        Equal(Color.FromArgb(52, 211, 153), QuotaColorScale.ForRemaining(100), "full quota is green");
        Equal(QuotaColorScale.ForRemaining(0), QuotaColorScale.ForRemaining(-10), "values below zero clamp");
        Equal(QuotaColorScale.ForRemaining(100), QuotaColorScale.ForRemaining(110), "values above 100 clamp");

        var distinctWholePercentColors = Enumerable.Range(0, 101)
            .Select(remaining => QuotaColorScale.ForRemaining(remaining).ToArgb())
            .Distinct()
            .Count();
        Equal(true, distinctWholePercentColors >= 95, "whole-percent values form a continuous color scale");

        for (var remaining = 0; remaining < 100; remaining++)
        {
            var current = QuotaColorScale.ForRemaining(remaining);
            var next = QuotaColorScale.ForRemaining(remaining + 1);
            var largestChannelStep = Math.Max(
                Math.Abs(next.R - current.R),
                Math.Max(Math.Abs(next.G - current.G), Math.Abs(next.B - current.B)));
            Equal(true, largestChannelStep <= 7, $"no visible color jump at {remaining}%");
        }
    }

    static void TestNativeBackgroundPaletteContract()
    {
        Equal(4, QuotaBackgroundPalette.All.Count, "four curated background presets");
        Equal(
            "midnight,graphite,navy,plum",
            string.Join(',', QuotaBackgroundPalette.All.Select(theme => theme.Id)),
            "background preset ids remain stable");

        var midnight = QuotaBackgroundPalette.Resolve(null);
        Equal("midnight", midnight.Id, "missing palette uses the original background");
        Equal(Color.FromArgb(7, 7, 7), midnight.Outer, "neutral outer background is exact");
        Equal(Color.FromArgb(15, 15, 15), midnight.ProviderGroup, "neutral provider group background is exact");
        Equal(Color.FromArgb(25, 25, 25), midnight.QuotaGroup, "neutral quota group background is exact");
        Equal(Color.FromArgb(12, 12, 12), midnight.Popover, "neutral popover background is exact");
        Equal("midnight", QuotaBackgroundPalette.Resolve("unknown").Id, "unknown palette fails safely");
        Equal(Color.FromArgb(7, 28, 44), QuotaBackgroundPalette.Resolve("NAVY").ProviderGroup, "palette ids normalize case");
        Equal(Color.FromArgb(11, 38, 56), QuotaBackgroundPalette.Resolve("NAVY").QuotaGroup, "navy quota group is exact");
        var graphite = QuotaBackgroundPalette.Resolve("graphite");
        Equal(Color.FromArgb(8, 9, 11), graphite.Outer, "graphite outer background is neutral charcoal");
        Equal(Color.FromArgb(18, 19, 22), graphite.ProviderGroup, "graphite provider group is visibly distinct");
        Equal(Color.FromArgb(27, 28, 31), graphite.QuotaGroup, "graphite quota group is visibly distinct");
        Equal(Color.FromArgb(16, 17, 20), graphite.Popover, "graphite popover is neutral charcoal");

        foreach (var theme in QuotaBackgroundPalette.All)
        {
            Equal(255, theme.Outer.A, $"{theme.Id} outer background is opaque");
            Equal(255, theme.ProviderGroup.A, $"{theme.Id} provider group background is opaque");
            Equal(255, theme.QuotaGroup.A, $"{theme.Id} quota group background is opaque");
            Equal(255, theme.Popover.A, $"{theme.Id} popover background is opaque");
        }

        var miniSettings = new AppSettings
        {
            Locale = "en",
            UseTaskbarRings = true,
            EnableAnimations = false,
            BackgroundPalette = "midnight",
        };
        using (var mini = new BarForm(
                   miniSettings,
                   TaskbarMiniCaptureSnapshot(includeClaude: false),
                   renderOnly: true,
                   renderDpi: 96))
        {
            mini.ApplySettings(new AppSettings
            {
                Locale = "en",
                UseTaskbarRings = true,
                EnableAnimations = false,
                BackgroundPalette = "graphite",
            });
            mini.CreateControl();
            using var bitmap = new Bitmap(mini.ClientSize.Width, mini.ClientSize.Height, PixelFormat.Format32bppPArgb);
            mini.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            var pixels = new Dictionary<int, int>();
            for (var y = 0; y < bitmap.Height; y++)
            {
                for (var x = 0; x < bitmap.Width; x++)
                {
                    var argb = bitmap.GetPixel(x, y).ToArgb();
                    pixels[argb] = pixels.GetValueOrDefault(argb) + 1;
                }
            }
            Equal(true, mini.ClientSize.Width <= GlassDockLayout.Width, "a palette change does not resize the glass dock");
            Equal(true, pixels.Any(pair => (pair.Key >>> 24) != 0), "a palette change still leaves the glass dock painted");
        }

        using var settingsForm = new SettingsForm(
            new AppSettings { Locale = "en", BackgroundPalette = "navy" },
            192);
        LayoutControlTree(settingsForm);
        var paletteIds = QuotaBackgroundPalette.All.Select(theme => theme.Id).ToHashSet(StringComparer.Ordinal);
        var paletteButtons = DescendantControls(settingsForm)
            .OfType<System.Windows.Forms.Button>()
            .Where(button => button.Tag is string id && paletteIds.Contains(id))
            .ToArray();
        Equal(4, paletteButtons.Length, "settings exposes every background preset");
        Equal(
            2,
            paletteButtons.Single(button => Equals(button.Tag, "navy")).FlatAppearance.BorderSize,
            "selected palette has a strong outline");
        Equal(
            true,
            paletteButtons.All(button => button.Parent is not null
                && button.Left >= 0
                && button.Right <= button.Parent.ClientSize.Width),
            "palette choices remain inside the settings row at 192 DPI");
    }
}
