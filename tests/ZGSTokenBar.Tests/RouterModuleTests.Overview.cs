using System.Diagnostics;
using System.Drawing;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;
using ZGSTokenBar.PluginSdk;

internal static partial class RouterModuleTests
{
    private static JsonElement SampleVerifyOverview(int blocked = 0, int queued = 2, int active = 1, int completed = 5) => JsonSerializer.SerializeToElement(new
    {
        available = true,
        daemonPid = 105116,
        counts = new { queued, active, blocked, completed, failed = 0 },
        branchLocks = active > 0 ? new object[] { new { branch = "POB:/main", submissionId = "sub00001" } } : Array.Empty<object>(),
        slots = new object[]
        {
            new
            {
                slotId = "POB_Verify_01", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_01",
                editorMode = "batchmode", state = "clean",
                loadedChangeset = 20154, pendingCount = 0, editorPid = 9101,
                editorModeActive = "batchmode", editorRamMb = 1433.6, editorRunsSinceRestart = 3,
                leaseSubmissionId = "", lastError = "",
            },
            new
            {
                slotId = "POB_Verify_02", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_02",
                editorMode = "batchmode", state = "leased",
                loadedChangeset = 20154, pendingCount = 2, editorPid = 9102,
                editorModeActive = "batchmode", editorRamMb = 1638.4, editorRunsSinceRestart = 4,
                leaseSubmissionId = "a1b2c3d4e5f67890",
                leaseOwner = new { agent = "pro1", title = "HUD 修复" },
                lastError = "",
            },
            new
            {
                slotId = "POB_Verify_03", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_03",
                editorMode = "batchmode", state = "dirty_blocked",
                loadedChangeset = 20153, pendingCount = 1, editorPid = 9103,
                editorModeActive = "batchmode", editorRamMb = 1536.0, editorRunsSinceRestart = 1,
                leaseSubmissionId = "", lastError = "检测到未归属修改",
                dirtySummary = new { pending = new[] { "Assets/Scripts/TestAsset.asset" } },
            },
            new
            {
                slotId = "POB_Verify_04", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_04",
                editorMode = "on_demand_gui", state = "clean",
                loadedChangeset = 20154, pendingCount = 0, editorPid = (int?)null,
                editorModeActive = "", editorRamMb = (double?)null, editorRunsSinceRestart = 0,
                leaseSubmissionId = "", lastError = "",
            },
        },
        active = new object[]
        {
            new
            {
                id = "a1b2c3d4e5f67890", displayName = "HUD 修复", phase = "verifying",
                slotId = "POB_Verify_02", fileCount = 2,
                startedAt = (double)(DateTimeOffset.UtcNow.ToUnixTimeSeconds() - 42),
            },
        },
        queued = new object[]
        {
            new { id = "b2c3d4e5f6789012", displayName = "背包排序校验", phase = "queued", slotId = "", fileCount = 3 },
        },
        recent = new object[]
        {
            new
            {
                id = "c3d4e5f678901234", displayName = "预编+EditMode实测", phase = "completed", outcome = "completed",
                slotId = "POB_Verify_02", fileCount = 0, landedChangeset = (int?)null,
                startedAt = 1000.0, finishedAt = 1045.0,
            },
            new
            {
                id = "d4e5f67890123456", displayName = "ZOS-1320 修复", phase = "completed", outcome = "completed",
                slotId = "POB_Verify_01", fileCount = 4, landedChangeset = 20178,
                startedAt = 900.0, finishedAt = 975.0,
            },
        },
    });

    private static void VerifyPoolOverview(string? captureDirectory)
    {
        using var legacy = new Fixture();
        using var legacyClient = new RouterMonitorClient(legacy);
        var legacySnap = legacyClient.SnapshotAsync().GetAwaiter().GetResult();
        Check(!legacySnap.SupportsVerifyOverview && legacySnap.VerifyOverview is null
            && legacy.Routes.All(uri => uri.AbsolutePath != "/api/verify/overview"),
            "Monitors without verify-overview capability do not receive verify requests");

        using var handler = new Fixture { AdvertiseVerifyOverview = true };
        using var client = new RouterMonitorClient(handler);
        var single = client.SnapshotAsync(Fixture.Project).GetAwaiter().GetResult();
        Check(single.SupportsVerifyOverview && single.VerifyOverview is { ValueKind: JsonValueKind.Object }
            && RouterJson.Boolean(single.VerifyOverview.Value, "available"),
            "Single-project snapshot reads /api/verify/overview when advertised");

        var all = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Check(all.SupportsVerifyOverview && all.VerifyOverview is { ValueKind: JsonValueKind.Object }
            && RouterJson.Integer(RouterJson.Field(all.VerifyOverview.Value, "counts"), "queued") == 2,
            "All-project snapshot reads /api/verify/overview when advertised");

        var direct = client.ReadVerifyOverviewAsync().GetAwaiter().GetResult();
        Check(RouterJson.Boolean(direct, "available") && RouterJson.Rows(direct, "slots").Count() == 4,
            "Direct ReadVerifyOverviewAsync returns raw verify pool overview");

        var model = RouterVerifyOverviewModel.Parse(direct);
        Check(model.Pool?.Limit == 0, "Older snapshots do not invent a concurrency limit");
        var stamp = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        JsonElement DispatchSample(long time, int owner = 90) => JsonSerializer.SerializeToElement(new
        {
            available = true, daemonPid = 90,
            admission = new { sampledAt = time, pid = owner, limit = 2, testLimit = 1,
                pressure = "cpu", cpuPercent = 93.2, availableMb = 16384 },
            counts = new { active = 7, blocked = 4, running = 1, blockedSlots = 1, gateWaiting = 1, cleanupWaiting = 1 },
            slots = new[] {
                new { slotId = "POB_Verify_01", state = "leased", leaseSubmissionId = "live" },
                new { slotId = "POB_Verify_02", state = "dirty_blocked", leaseSubmissionId = "late" },
                new { slotId = "POB_Verify_03", state = "clean", leaseSubmissionId = "" },
            },
            active = new object[] {
                new { id = "old", slotId = "POB_Verify_03", phase = "blocked_needs_operator" },
                new { id = "live", slotId = "POB_Verify_01", phase = "awaiting_commit_gate" },
                new { id = "late", slotId = "POB_Verify_02", phase = "blocked_needs_operator", cleanupRecovery = "waiting" },
            },
        });
        var adaptive = RouterVerifyOverviewModel.Parse(DispatchSample(stamp));
        Check(adaptive.Pool is { Limit: 2, TestLimit: 1, Running: 1, BlockedSlots: 1 }
            && adaptive.Blocked == 1 && adaptive.Active == 1 && adaptive.Slots[2].ActiveSubmission is null
            && adaptive.AccessibleSummary().Contains("上限 2")
            && adaptive.SummaryTooltip().Contains("CPU 繁忙")
            && adaptive.SummaryTooltip().Contains("测试上限 1")
            && adaptive.SummaryTooltip().Contains("待签入 1")
            && RouterVerifyOverviewModel.PillLabel(adaptive.Slots[0]) == "01 待签"
            && RouterVerifyOverviewModel.PillLabel(adaptive.Slots[1]) == "02 等清场",
            "Admission, gate and cleanup reflect current leases, not historical blocked jobs");
        Check(VerifyPoolStatus.Read(DispatchSample(stamp - 100)).Limit == 0
            && VerifyPoolStatus.Read(DispatchSample(stamp, 91)).Limit == 0,
            "Ignore stale admission data and a previous daemon's limit");
        var slot2Tip = RouterVerifyOverviewModel.SlotTooltip(model.Slots[1]);
        var summaryTip = model.SummaryTooltip();
        Check(model.Available && model.DaemonPid == 105116 && model.Slots.Count == 4
            && RouterVerifyOverviewModel.PillLabel(model.Slots[0]) == "01 就绪"
            && RouterVerifyOverviewModel.PillLabel(model.Slots[1]) == "02 验证"
            && RouterVerifyOverviewModel.PillLabel(model.Slots[2]) == "03 待清"
            && RouterVerifyOverviewModel.PillLabel(model.Slots[3]) == "04 待机"
            && RouterVerifyOverviewModel.PillAccent(model.Slots[0]) == UiTokens.Positive
            && RouterVerifyOverviewModel.PillAccent(model.Slots[1]) == UiTokens.Info
            && RouterVerifyOverviewModel.PillAccent(model.Slots[2]) == UiTokens.Negative
            && RouterVerifyOverviewModel.PillAccent(model.Slots[3]) == UiTokens.Muted
            && slot2Tip.Contains("当前任务：HUD 修复") && slot2Tip.Contains("验测中") && slot2Tip.Contains("pro1")
            && model.Slots[1].LeaseOwnerLabel == "pro1 · HUD 修复" && slot2Tip.Split("HUD 修复").Length == 2
            && RouterVerifyOverviewModel.SlotTooltip(model.Slots[2]).Contains("TestAsset.asset")
            && summaryTip.Contains("背包排序校验") && summaryTip.Contains("仅验 · 02")
            && summaryTip.Split(Environment.NewLine).Length <= 3 && slot2Tip.Split(Environment.NewLine).Length <= 3
            && !slot2Tip.Contains("PID") && model.RecentSubmissions.Any(item => item.LandedChangeset == 20178),
            "RouterVerifyOverviewModel parses slots, distinct accents, Chinese phases, active task bindings and recent history");

        var labeled = RouterVerifyOverviewModel.Parse(JsonSerializer.SerializeToElement(new
        {
            available = true,
            daemonPid = 90804,
            counts = new { queued = 0, running = 0, blockedSlots = 0, completed = 2, failed = 0 },
            slots = new object[]
            {
                new { slotId = "POB_Verify_01", displayLabel = "POB 无头", editorMode = "batchmode", state = "clean", editorModeActive = "batchmode", loadedChangeset = 20342 },
                new { slotId = "POB_Verify_02", displayLabel = "POB 冷备无头01", editorMode = "batchmode", state = "offline", editorModeActive = "", loadedChangeset = 20342 },
                new { slotId = "POB_Verify_03", displayLabel = "POB GUI", editorMode = "gui", state = "clean", editorModeActive = "gui", editorPid = 64592, loadedChangeset = 20342 },
                new { slotId = "POB_Verify_04", displayLabel = "POB 冷备无头02", editorMode = "batchmode", state = "offline", editorModeActive = "", loadedChangeset = 20342 },
            },
            active = Array.Empty<object>(),
            queued = Array.Empty<object>(),
            recent = new object[] { new { id = "r1", displayName = "实录验收", phase = "completed", slotId = "POB_Verify_03" } },
            branchLocks = Array.Empty<object>(),
        }));
        var guiTip = RouterVerifyOverviewModel.SlotTooltip(labeled.Slots[1]);
        Check(labeled.Slots.Count == 2 && labeled.AllSlots.Count == 4 && labeled.OfflineStandbyCount == 2
            && RouterVerifyOverviewModel.PillLabel(labeled.Slots[0]) == "POB 无头 就绪"
            && RouterVerifyOverviewModel.PillLabel(labeled.Slots[1]) == "POB GUI 就绪"
            && guiTip.Contains("POB GUI (POB_Verify_03)") && guiTip.Contains("就绪（热待命）")
            && labeled.SummaryTooltip().Contains("POB GUI") && labeled.SummaryTooltip().Contains("冷备 2"),
            "Dynamic multi-project labels hide offline standby slots from pills while retaining full metadata");

        var hintText = slot2Tip.Split(Environment.NewLine, 2);
        using (var card = new TaskbarHintPopoverForm())
        using (var hint = card.RenderForTest(hintText[0], hintText[1],
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 144, maxLines: 3))
        {
            Check(hint.Height == (int)Math.Round(1.5 * (TaskbarHintPopoverForm.LogicalBodyHeightFor(hintText[1]) + 8)),
                "A slot hint fits a title and two short lines in the shared card");
            using var longHint = card.RenderForTest(hintText[0], new string('长', 200) + slot2Tip,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 144, maxLines: 3);
            Check(longHint.Height == hint.Height, "Wrapping a long title cannot grow the hint beyond three visual lines");
            if (captureDirectory is not null) hint.Save(Path.Combine(captureDirectory, "router-slot-hint-144.png"));
        }

        // Router observer publishes verify summary fields (<= 8 items) and promotes idle blocked state to attention.
        using (var plugin = new RouterPlugin(new RouterMonitorClient(handler)))
        {
            var runningReading = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
            Check(runningReading.Connected && runningReading.Card is { Summary.Count: 8 },
                "RouterPlugin verify pool card satisfies summary-item limit (<= 8)");
            var runningSummary = runningReading.Card!.Summary.ToDictionary(item => item.LabelKey);
            Check(runningSummary["router.verify.slots"].Value.Text == "1/3 就绪 · 1 验证 · 1 待清"
                && runningSummary["router.verify.queued"].Value.Integer == 2
                && runningSummary["router.verify.queued"].Status == "running",
                "RouterPlugin attaches verify pool summary metrics when available");

            handler.Empty = true;
            handler.VerifyOverviewPayload = SampleVerifyOverview(blocked: 1, queued: 0, active: 0);
            var blockedReading = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
            Check(blockedReading.Connected && blockedReading.Card is not null,
                "Blocked verify pool card refreshes cleanly");
            var blockedSummary = blockedReading.Card!.Summary.ToDictionary(item => item.LabelKey);
            Check(blockedSummary["router.state"].Status == "attention"
                && blockedSummary["router.phase"].Value.Text == "验证阻塞 1"
                && blockedSummary["router.verify.queued"].Status == "attention",
                "Idle Router card surfaces verify pool blocked items as attention");
        }

        handler.Empty = false;
        var slot02Key = new string('e', 64);
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
        {
            new { key = Fixture.Project, name = "POB", projectPath = @"D:\unity\projects\POB", mode = "direct", pending = 2, running = true, recorded = 76, legacyTasks = 0 },
            new { key = slot02Key, name = "POB_Verify_02", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_02", mode = "direct", pending = 1, running = true, recorded = 18, legacyTasks = 0 },
        });
        handler.VerifyOverviewPayload = SampleVerifyOverview(blocked: 0, queued: 2, active: 1, completed: 5);
        Check(MonitorPanelForm.LayoutScale(2f, new Rectangle(0, 0, 1024, 728)) == 1.25f,
            "Short desktop retains the minimum readable layout at 200% DPI");
        foreach (var (scale, shortScreen) in new[] { (1f, false), (1.5f, false), (2f, false), (2f, true) })
        {
            using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
            { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
            var area = shortScreen ? new Rectangle(-30000, -30000, 1024, 728)
                : new Rectangle(-30000, -30000, (int)(1440 * scale), (int)(1000 * scale));
            var theme = QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette);
            form.Prewarm(scale, theme, area);
            // Each viewport observes its own fresh sample, even on a busy desktop.
            handler.ProjectViews[slot02Key] = SecondActiveProject("0:42");
            Pump(form.WarmInBackgroundAsync());
            form.PinChanged += (_, pinned) => form.SetPinned(pinned);
            form.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), false, scale, theme, area);
            form.Show();
            var controls = AllControls(form).ToArray();
            var board = controls.OfType<RouterVerifyBoard>().Single();
            var grids = controls.OfType<RouterGrid>().Where(g => g.Columns.Contains("priority") || g.Columns.Count == 6).ToArray();
            var more = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "更多项目");
            var primary = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "筛选主工作区");
            var allProjects = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "全部项目");
            Check(allProjects.Visible && allProjects.Text == "全部" && allProjects.Selected && !primary.Selected
                && allProjects.Parent == primary.Parent && allProjects.Right <= primary.Left
                && !controls.OfType<RouterButton>().Any(b => b.Text.StartsWith("只看 ")),
                "All and primary filters share the workspace row with no duplicate clear chip");
            var queue = grids.Single(g => g.Columns.Contains("priority"));
            var history = grids.Single(g => g.ColumnCount == 6);
            Check(!form.DetailsVisible && board.Visible && board.Model.Slots.Count == 4
                && board.AccessibleDescription!.Contains("验证池 1/3 就绪 · 1 待机 · 1 验证 · 1 待清")
                && primary.Text == "POB" && queue.RowCount == 3 && history.RowCount == 4
                && grids.All(g => g.Visible && !g.ShowCellToolTips && !g.ColumnHeadersVisible && !g.Columns["source"]!.Visible)
                && !queue.Columns["priority"]!.Visible && history.Columns["createdLocal"]!.Visible && history.Columns["task"]!.DisplayIndex == 0
                && !controls.OfType<RouterHistoryMetricsStrip>().Any(strip => strip.Visible),
                $"Compact hover shows four slots, three waiting tasks and four results at {scale}x, {form.Size}, "
                + string.Join(", ", grids.Select(g => $"grid {g.Size} visible={g.Visible} rows={g.RowCount}")));
            if (shortScreen && captureDirectory is not null)
                Save(form, Path.Combine(captureDirectory, "router-short-200.png"));
            var menu = form.BuildProjectMenu();
            Check(menu.Items.Cast<System.Windows.Forms.ToolStripMenuItem>().Any(item => Equals(item.Tag, slot02Key))
                && form.BuildProjectMenu().Items.Count == 2, "More projects uses registered keys and never accumulates duplicates");
            int ColumnLeft(RouterGrid grid, string name) => grid.PointToScreen(grid.GetColumnDisplayRectangle(grid.Columns[name]!.Index, false).Location).X;
            Check(Math.Abs(ColumnLeft(queue, "task") - ColumnLeft(history, "task")) <= 2
                && Math.Abs(ColumnLeft(queue, "wait") - ColumnLeft(history, "executionSeconds")) <= 2,
                $"Compact task and duration columns line up at {scale}x");
            var boardBounds = board.RectangleToScreen(board.ClientRectangle);
            var bounds = form.Bounds;
            var track = System.Windows.Forms.SystemInformation.MaxWindowTrackSize;
            var effectiveScale = MonitorPanelForm.LayoutScale(scale, area);
            var expectedWidth = Math.Min((int)(680 * effectiveScale), Math.Min(area.Width, track.Width) - (int)(16 * effectiveScale));
            var expectedHeight = Math.Min((int)(600 * effectiveScale), Math.Min(area.Height, track.Height) - (int)(28 * effectiveScale))
                + (int)(8 * effectiveScale);
            Check(bounds.Size == new Size(expectedWidth, expectedHeight) && area.Contains(bounds),
                $"Enlarged panel respects the host track limit at {scale}x: {bounds.Size}, limit {track}");
            var header = more.RectangleToScreen(more.ClientRectangle);
            var geometryChanges = 0;
            form.LocationChanged += (_, _) => geometryChanges++;
            form.SizeChanged += (_, _) => geometryChanges++;
            if (scale == 1f) CheckProjectReplacement(form, handler, queue, history, slot02Key);
            if (scale == 2f)
            {
                handler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
                var pending = form.OpenAllHistoryAsync();
                Check(!pending.IsCompleted && grids.All(g => g.Visible) && board.Visible,
                    "Slow history cannot hide the workspace or queue");
                handler.HoldHistory.SetResult();
                Pump(pending);
                handler.HoldHistory = null;
            }
            Pump(form.OpenAllHistoryAsync());
            Check(form.DetailsVisible && grids.All(g => g.Columns["source"]!.Visible)
                && board.RectangleToScreen(board.ClientRectangle) == boardBounds
                && Math.Abs(ColumnLeft(queue, "source") - ColumnLeft(history, "source")) <= 2,
                "In-place details restore aligned source columns");
            var reads = handler.Routes.Count;
            Pump(form.ShowOverviewAsync());
            Pump(form.OpenAllHistoryAsync());
            Check(form.Pinned && form.Bounds == bounds && geometryChanges == 0
                && more.RectangleToScreen(more.ClientRectangle) == header && handler.Routes.Count == reads,
                $"Cached history and project focus stay in place without extra requests at {scale}x");
            Check(grids.All(g => g.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(r => r.Height)
                <= g.ClientSize.Height - (g.ColumnHeadersVisible ? g.ColumnHeadersHeight : 0)),
                $"Both grids show whole rows at {scale}x: " + string.Join(", ", grids.Select(g => $"{g.RowCount}x{g.RowTemplate.Height} / {g.ClientSize.Height}-{g.ColumnHeadersHeight}")));
            // Paint board so hit regions are populated.
            using (var bmp = new Bitmap(board.Width, board.Height))
                board.DrawToBitmap(bmp, board.ClientRectangle);
            var slot01Bounds = board.GetSlotRowBounds("POB_Verify_01");
            var slot02Bounds = board.GetSlotRowBounds("POB_Verify_02");
            Check(!slot01Bounds.IsEmpty && slot01Bounds.Top == slot02Bounds.Top && slot01Bounds.Right <= slot02Bounds.Left + .01f
                && board.GetSlotRowBounds("POB_Verify_04").Top == slot01Bounds.Top,
                $"All four slots form one row at {scale}x");

            typeof(RouterVerifyBoard).GetMethod("OnMouseMove", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
                .Invoke(board, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.None, 0, (int)(slot01Bounds.X + 20), (int)(slot01Bounds.Y + slot01Bounds.Height / 2), 0)]);
            Check(board.PointerTooltip.Contains("POB_Verify_01") && board.PointerTooltip.Contains("cs:20154")
                && board.Cursor == System.Windows.Forms.Cursors.Hand,
                $"Hovering a Verify Board slot row surfaces exact slot tooltip and hand cursor (scale={scale})");

            Pump(form.SetDetailsAsync(false));
            RouterVerifySlotView? inspectedSlot = null;
            board.InspectSlotQueueRequested += (_, s) => inspectedSlot = s;
            typeof(RouterVerifyBoard).GetMethod("OnMouseClick", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
                .Invoke(board, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.Left, 1, (int)(slot02Bounds.X + slot02Bounds.Width / 2), (int)(slot02Bounds.Y + slot02Bounds.Height / 2), 0)]);
            void WaitForProject(string expected)
            {
                var waitSwitch = Stopwatch.StartNew();
                while (form.Snapshot?.ProjectKey != expected && waitSwitch.Elapsed < TimeSpan.FromSeconds(4))
                {
                    System.Windows.Forms.Application.DoEvents();
                    Thread.Sleep(5);
                }
            }
            WaitForProject(slot02Key);
            Check(inspectedSlot is { SlotId: "POB_Verify_02" }
                && form.Snapshot?.ProjectKey == slot02Key,
                $"One click on slot 02 filters to its exact registered project (scale={scale})");

            Check(board.Visible && primary.Visible && board.SelectedSlotId == "POB_Verify_02"
                && RouterJson.Text(form.Snapshot!.View, "projectKey") == slot02Key && !form.DetailsVisible,
                "A selected slot keeps the whole strip and workspace visible with the correct project view");
            Check(allProjects.Visible && !allProjects.Selected, "A slot keeps All accessible");
            allProjects.PerformClick();
            WaitForProject(RouterMonitorClient.AllProjects);
            Check(form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects && board.Visible && allProjects.Selected,
                "The return shortcut restores all projects in one step");
            primary.PerformClick();
            WaitForProject(Fixture.Project);
            Check(form.Snapshot?.ProjectKey == Fixture.Project && !allProjects.Selected && board.Visible && primary.Selected,
                $"The primary project filters the records without navigating away ({scale}x, {form.FreshnessText}, selected={primary.Selected}, all={allProjects.Selected}, board={board.Visible})");
            Pump(form.SetDetailsAsync(true));
            CheckDetailGeometry(form, controls, queue, history);
            var scope = form.HistoryScope;
            var filterButton = controls.OfType<RouterButton>().Single(button => button.AccessibleName == "筛选记录");
            var search = controls.OfType<System.Windows.Forms.TextBox>().Single();
            filterButton.PerformClick();
            search.Text = "focus";
            Pump(form.ApplyHistoryFiltersAsync());
            allProjects.PerformClick();
            WaitForProject(RouterMonitorClient.AllProjects);
            Check(form.DetailsVisible && form.HistoryScope == scope && allProjects.Selected && !primary.Selected
                && form.Bounds == bounds && filterButton.Selected && search.Visible && search.Text == "focus",
                "All keeps the current date range, search, details and viewport");
            Pump(form.SelectProjectAsync(Fixture.Project));
            form.ConfigureFor(new Rectangle(area.X + 464, area.Bottom, 48, 44), true, scale, theme, area);
            Check(form.Bounds == bounds && geometryChanges == 0, "Pinned details survive a live dock icon shift");
            Pump(form.SetDetailsAsync(false));
            var beforeFilter = form.Bounds;
            Pump(form.InspectVerifySlotAsync(board.Model.Slots[1]));
            Check(form.Snapshot?.ProjectKey == slot02Key && board.SelectedSlotId == "POB_Verify_02"
                && !primary.Selected && form.Bounds == beforeFilter, "Direct switching leaves the anchor and other targets in place");
            Pump(form.InspectVerifySlotAsync(board.Model.Slots[1]));
            Check(form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects && board.SelectedSlotId is null
                && allProjects.Selected && geometryChanges == 0, "Selecting the same slot clears the filter");
            Pump(form.SelectProjectAsync(Fixture.Project));
            Pump(form.OpenAllHistoryAsync());
            Check(form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects
                && form.HistoryScope == RouterHistoryRangeKind.All && board.Visible && form.Bounds == bounds,
                $"All history clears the slot filter without replacing the panel at {scale}x");
            form.Hide();
            form.PrepareOverview();
            Check(!form.DetailsVisible, "A new hover is compact");
            form.Show();
            form.ApplyUnavailable("当前状态读取超时");
            Check(form.VerifySupport == VerifySupportState.Supported
                && form.VerifyObservation == VerifyObservationState.Unavailable
                && board.Visible && board.Model.Slots.Count == 4
                && form.VerifyQueueCount is null && form.RecentCount == 0
                && form.FreshnessText == "响应超时 · 状态未确认",
                $"Unavailable state retains confirmed v5 Verify Board layout as read-only without flashing back to Legacy (scale={scale})");
            form.Close();
        }

        handler.ProjectViews[slot02Key] = SecondActiveProject("0:42");
        CheckShortOverview(handler, fourProjects: false);
        CheckAdditionalOverviewStates(captureDirectory);
        CheckVerifyStateMachineStability();
    }

    private static void CheckDetailGeometry(RouterMonitorForm form, System.Windows.Forms.Control[] controls,
        RouterGrid queue, RouterGrid history)
    {
        var filter = controls.OfType<RouterButton>().Single(button => button.AccessibleName == "筛选记录");
        var panel = form.Bounds;
        var table = history.RectangleToScreen(history.ClientRectangle);
        foreach (var filtering in new[] { false, true, false })
        {
            if (filter.Selected != filtering) filter.PerformClick();
            System.Windows.Forms.Application.DoEvents();
            Check(form.Bounds == panel && history.RectangleToScreen(history.ClientRectangle) == table
                && filter.Selected == filtering, $"Filters and timing share a row without moving the results at {panel.Size}, "
                + $"filter={filter.Selected}, expected={table}, actual={history.RectangleToScreen(history.ClientRectangle)}");
            foreach (var grid in new[] { queue, history })
            {
                Check(grid.ColumnHeadersVisible && grid.RowCount > 0 && grid.Rows.Cast<System.Windows.Forms.DataGridViewRow>()
                    .Sum(row => row.Height) + grid.ColumnHeadersHeight <= grid.ClientSize.Height,
                    $"Every detail table has labels and only complete rows at {panel.Size}");
                Check(grid.Columns.Cast<System.Windows.Forms.DataGridViewColumn>().Where(c => c.Visible)
                    .Sum(c => c.Width) == grid.ClientSize.Width, "Columns fit the full client width");
            }
            foreach (var control in controls.Where(c => c.Visible && c is RouterButton or RouterCombo
                or System.Windows.Forms.Label { TextAlign: ContentAlignment.MiddleCenter }))
                Check(control.Parent!.ClientRectangle.Contains(control.Bounds),
                    $"No clipped detail controls at {panel.Size}: {control.AccessibleName ?? control.Text}");
        }
    }

    private static void CheckProjectReplacement(RouterMonitorForm form, Fixture handler,
        RouterGrid queue, RouterGrid history, string other)
    {
        var initial = form.Snapshot;
        var firstQueue = queue.Rows[0];
        var firstHistory = history.Rows[0];
        var stats = AllControls(form).OfType<RouterHistoryMetricsStrip>().Single();
        var initialData = stats.Data;
        var cleared = false;
        queue.RowsRemoved += (_, _) => cleared |= queue.RowCount == 0;
        history.RowsRemoved += (_, _) => cleared |= history.RowCount == 0;
        bool Unchanged() => form.Snapshot == initial && queue.RowCount == 3 && history.RowCount == 4
            && firstQueue == queue.Rows[0] && firstHistory == history.Rows[0] && stats.Data == initialData && !cleared;

        handler.HoldQueue = new(TaskCreationOptions.RunContinuationsAsynchronously);
        handler.FailQueue = true;
        var failing = form.SelectProjectAsync(Fixture.Project);
        Check(!failing.IsCompleted && Unchanged(), "Pending queue retains both grids and statistics");
        handler.HoldQueue.SetResult();
        Pump(failing);
        handler.HoldQueue = null;
        handler.FailQueue = false;
        Check(Unchanged() && form.FreshnessText.Contains("切换失败"), "A failed read leaves the previous scope intact");

        handler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var superseded = form.SelectProjectAsync(other);
        Check(!superseded.IsCompleted && Unchanged(), "A ready queue cannot replace the previous scope before history");
        var historyReads = handler.Routes.Count(route => route.AbsolutePath == "/api/history");
        var queueReads = handler.Routes.Count(route => route.AbsolutePath == "/api/queue");
        var primary = form.SelectProjectAsync(Fixture.Project);
        Check(handler.Routes.Count(route => route.AbsolutePath == "/api/history") == historyReads
            && handler.Routes.Count(route => route.AbsolutePath == "/api/queue") == queueReads + 1,
            "First primary selection reuses its own overview history and still obtains a live queue");
        handler.HoldHistory.SetResult();
        handler.HoldHistory = null;
        Pump(Task.WhenAll(superseded, primary));
        Check(form.Snapshot?.ProjectKey == Fixture.Project && firstQueue == queue.Rows[0] && firstHistory == history.Rows[0]
            && !cleared && handler.Posts == 0, "A second selection supersedes the first without clearing or controlling");
        Pump(form.SetDetailsAsync(true));
        var controls = AllControls(form).OfType<RouterButton>().ToArray();
        var filter = controls.Single(b => b.AccessibleName == "筛选记录");
        var filterTransitions = 0;
        filter.EnabledChanged += (_, _) => filterTransitions++;
        queue.Rows[1].Selected = true;
        var move = controls.Single(b => b.AccessibleName == "上移");
        Check(move.Enabled, "A valid selected queue item has actions before switching");
        var actionTransitions = 0;
        move.EnabledChanged += (_, _) => actionTransitions++;
        handler.HoldQueue = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var polling = form.RefreshQueueAsync();
        move.PerformClick();
        Check(!polling.IsCompleted && handler.Posts == 0 && actionTransitions == 0,
            "A routine queue poll cannot flash actions or execute a stale move");
        handler.HoldQueue.SetResult();
        Pump(polling);
        handler.HoldQueue = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var switching = form.SelectProjectAsync(other);
        move.PerformClick();
        Check(!switching.IsCompleted && handler.Posts == 0 && filterTransitions == 0,
            "Pending selection blocks commands immediately without dimming the toolbar");
        handler.HoldQueue.SetResult();
        Pump(switching);
        handler.HoldQueue = null;
        Check(form.Snapshot?.ProjectKey == other && handler.Posts == 0, "A pending command is never replayed");

        Pump(form.SelectProjectAsync(RouterMonitorClient.AllProjects));
        Pump(form.RefreshViewAsync(forceHistory: true));
        var reads = handler.Routes.Count;
        form.Hide();
        form.PrepareOverview();
        Check(!cleared && form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects
            && history.RowCount == 4 && queue.RowCount == 3 && handler.Routes.Count == reads,
            "A fresh first page survives reopening without an empty frame or another read");
        form.Show();
        Pump(form.SetDetailsAsync(true));
        Pump(form.SetDetailsAsync(false));
        Check(!cleared && handler.Routes.Count == reads && history.RowCount == 4 && queue.RowCount == 3,
            "Density changes reuse the current data and keep rows bound");
    }

    private static void CheckAdditionalOverviewStates(string? directory)
    {
        using var many = CreateFourPrimaryProjectsVerifyFixture();
        CheckShortOverview(many, fourProjects: true, directory);
        CheckQuietOverview(directory);
    }

    private static void CheckShortOverview(Fixture fixture, bool fourProjects, string? directory = null)
    {
        using var form = new RouterMonitorForm(new RouterMonitorClient(fixture), observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        var area = new Rectangle(-30000, -30000, 1024, 728);
        form.ConfigureFor(new Rectangle(area.Left + 400, area.Bottom, 48, 44), fourProjects, 1.5f,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        form.Show();
        Pump(form.RefreshViewAsync());
        var board = AllControls(form).OfType<RouterVerifyBoard>().Single();
        var history = AllControls(form).OfType<RouterGrid>().Single(g => g.ColumnCount == 6);
        if (fourProjects)
        {
            var grid = AllControls(form).OfType<RouterGrid>().Single(g => g.AccessibleName == "当前项目任务");
            Check(grid.Visible && grid.RowCount == 4, "All four primary projects are present");
        }
        form.PerformLayout();
        System.Windows.Forms.Application.DoEvents();
        using var frame = new Bitmap(form.Width, form.Height);
        form.DrawToBitmap(frame, form.ClientRectangle);
        var first = board.GetSlotRowBounds("POB_Verify_01");
        var last = board.GetSlotRowBounds("POB_Verify_04");
        Check(!first.IsEmpty && !last.IsEmpty && first.Top == last.Top && last.Right <= board.Width + .01f
            && last.Bottom <= board.Height && history.Visible && history.RowCount > 0,
            "Short screens retain the single verification row and visible results");
        if (fourProjects)
        {
            var controls = AllControls(form).ToArray();
            var queue = controls.OfType<RouterGrid>().Single(g => g.Columns.Contains("priority"));
            var active = controls.OfType<RouterGrid>().Single(g => g.AccessibleName == "当前项目任务");
            var initial = board.RectangleToScreen(board.ClientRectangle);
            Pump(form.SetDetailsAsync(true));
            CheckDetailGeometry(form, controls, queue, history);
            Check(active.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Count(r => r.Visible) == 4
                && initial == board.RectangleToScreen(board.ClientRectangle),
                "All four project rows and the verification strip stay in place when expanding details");
            if (directory is not null) Save(form, Path.Combine(directory, "router-short-4proj-detail.png"));
        }
        if (directory is not null)
            frame.Save(Path.Combine(directory, fourProjects ? "router-short-4proj-144.png" : "router-short-overview-144.png"),
                System.Drawing.Imaging.ImageFormat.Png);
    }

    private static void CheckQuietOverview(string? directory = null)
    {
        using var fixture = new Fixture
        {
            Empty = true, HistoryItems = [], AdvertiseVerifyOverview = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[] { new { key = Fixture.Project, name = "POB", pending = 1, recorded = 0 } }),
            VerifyOverviewPayload = JsonSerializer.SerializeToElement(new
            {
                available = true, counts = new { active = 0, queued = 0 },
                slots = Enumerable.Range(1, 4).Reverse().Select(i => new { slotId = $"POB_Verify_{i:00}",
                    state = "clean", editorModeActive = "batchmode", loadedChangeset = 20180 }),
            }),
        };
        using var form = new RouterMonitorForm(new RouterMonitorClient(fixture), observe: false) { Opacity = 0 };
        var area = new Rectangle(-30000, -30000, 1920, 1080);
        form.ConfigureFor(new Rectangle(area.X + 500, area.Bottom, 48, 44), false, 1,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        form.Show();
        Pump(form.RefreshViewAsync());
        var quiet = form.Bounds;
        Check(form.WorkspaceStatus == "空闲" && quiet.Width == 680 && quiet.Height < 340 && form.RecentCount == 0
            && !AllControls(form).OfType<RouterGrid>().Any(g => g.Columns.Contains("priority") && g.Visible),
            "A pending catalog item is not necessarily queued, and idle hover has no blank results well");
        var board = AllControls(form).OfType<RouterVerifyBoard>().Single();
        Check(board.Model.Slots[0].ShortLabel == "01", "Slot order is stable across reversed responses");
        if (directory is not null) Save(form, Path.Combine(directory, "router-idle.png"));
        Pump(form.RefreshViewAsync());
        Check(form.Bounds == quiet, "Repeated snapshots keep the panel in place");
        form.ApplyUnavailable("当前状态读取失败");
        Check(form.Height == quiet.Height && form.Bottom == quiet.Bottom
            && board.Visible && form.VerifySupport == VerifySupportState.Supported
            && form.VerifyObservation == VerifyObservationState.Unavailable
            && form.VerifyQueueCount is null
            && form.WorkspaceStatus == "状态未确认" && form.RecentCount == 0,
            "Confirmed v5 panel keeps its verified layout anchored during transient outage and never reports idle");
        if (directory is not null) Save(form, Path.Combine(directory, "router-offline.png"));

        // Cold-start disconnect (before any v5 observation) still uses the compact offline banner.
        using var coldOffline = new RouterMonitorForm(new RouterMonitorClient(new Fixture { SimulateConnectionRefused = true }), observe: false) { Opacity = 0 };
        coldOffline.ConfigureFor(new Rectangle(area.X + 500, area.Bottom, 48, 44), false, 1,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        coldOffline.Show();
        coldOffline.ApplyUnavailable("当前状态读取失败");
        Check(coldOffline.Height < quiet.Height && coldOffline.VerifyQueueCount is null && coldOffline.WorkspaceStatus == "状态未确认",
            "Cold-start disconnect with no prior confirmed v5 observation remains compact and never reports idle");
        coldOffline.Close();
    }

    private static void CheckVerifyStateMachineStability()
    {
        var now = DateTimeOffset.UtcNow;
        var nowUnix = now.ToUnixTimeSeconds();
        var pobKey = Fixture.Project;
        var guiKey = new string('1', 64);
        var headlessKey = new string('2', 64);
        var headless02Key = new string('3', 64);
        var ze01Key = new string('4', 64);
        var ze02Key = new string('5', 64);
        var unknownKey = new string('6', 64);

        const string pobPath = @"D:\unity\projects\POB";
        const string guiPath = @"D:\unity\projects\_workspaces\POB_GUI";
        const string headlessPath = @"D:\unity\projects\_workspaces\POB_Headless";
        const string headless02Path = @"D:\unity\projects\_workspaces\POB_Headless_02";
        const string ze01Path = @"D:\unity\projects\_workspaces\ZE_Host_01";
        const string ze02Path = @"D:\unity\projects\_workspaces\ZE_Host_02";

        JsonElement BuildV5Overview(double? updatedAt, double? daemonHeartbeatAt = null) => JsonSerializer.SerializeToElement(new
        {
            available = true,
            updatedAt,
            daemonHeartbeatAt,
            daemonPid = 7001,
            historyRevision = 12L,
            counts = new { queued = 1, running = 1, blockedSlots = 0, completed = 9, failed = 0, cancelled = 0 },
            slots = new object[]
            {
                new { slotId = "POB_GUI", displayLabel = "POB GUI", projectPath = guiPath, editorMode = "on_demand_gui", state = "clean", repoBranchKey = "POB:/main", loadedChangeset = 21000 },
                new { slotId = "POB_Headless", displayLabel = "POB 无头01", projectPath = headlessPath, editorMode = "batchmode", editorModeActive = "batchmode", state = "leased", repoBranchKey = "POB:/main", loadedChangeset = 21000 },
                new { slotId = "POB_Headless_02", displayLabel = "POB 无头02", projectPath = headless02Path, editorMode = "batchmode", state = "offline", repoBranchKey = "POB:/main", loadedChangeset = 21000 },
                new { slotId = "ZE_Host_01", displayLabel = "ZE 01", projectPath = ze01Path, editorMode = "batchmode", editorModeActive = "batchmode", state = "clean", repoBranchKey = "ZE:/main", loadedChangeset = 500 },
                new { slotId = "ZE_Host_02", displayLabel = "ZE 02", projectPath = ze02Path, editorMode = "batchmode", state = "offline", repoBranchKey = "ZE:/main", loadedChangeset = 500 },
            },
            active = new object[] { new { id = "act1", displayName = "战斗回归", phase = "verifying", slotId = "POB_Headless", fileCount = 2, startedAt = (double)(nowUnix - 30) } },
            queued = new object[] { new { id = "q1", displayName = "菜单校验", phase = "queued", slotId = "", capability = "headless", repoBranchKey = "POB:/main", priority = "normal", createdAt = (double)(nowUnix - 15), queueOrder = 1 } },
            recent = Array.Empty<object>(),
        });

        // 1. Freshness evaluation distinguishes Fresh / Delayed (60-120s) / Stale (>120s or future skew < -30s or daemonHeartbeatAt stale).
        Check(VerifyQueue.EvaluateObservation(BuildV5Overview(nowUnix - 10, nowUnix - 10), now) == VerifyObservationState.Fresh
            && VerifyQueue.EvaluateObservation(BuildV5Overview(nowUnix - 90, nowUnix - 90), now) == VerifyObservationState.Delayed
            && VerifyQueue.EvaluateObservation(BuildV5Overview(nowUnix - 180, nowUnix - 180), now) == VerifyObservationState.Stale
            && VerifyQueue.EvaluateObservation(BuildV5Overview(nowUnix - 5, nowUnix - 150), now) == VerifyObservationState.Stale
            && VerifyQueue.EvaluateObservation(BuildV5Overview(nowUnix + 60, nowUnix), now) == VerifyObservationState.Stale
            && VerifyQueue.EvaluateObservation(JsonSerializer.SerializeToElement(new { available = true, updatedAt = "corrupt", slots = Array.Empty<object>(), counts = new { queued = 0 } }), now) == VerifyObservationState.Stale
            && VerifyQueue.EvaluateObservation(SampleVerifyOverview(), now) == VerifyObservationState.Fresh
            // F07: Bare { "available": true } or malformed slots/body types are structurally invalid and never Fresh.
            && !VerifyQueue.HasValidStructure(JsonSerializer.SerializeToElement(new { available = true }))
            && !VerifyQueue.HasValidStructure(JsonSerializer.SerializeToElement(new { available = true, slots = 1, counts = new { queued = 0 } }))
            && !VerifyQueue.HasValidStructure(JsonSerializer.SerializeToElement(new { available = true, slots = Array.Empty<object>() }))
            && !VerifyQueue.HasValidStructure(JsonSerializer.SerializeToElement(new { available = true, slots = Array.Empty<object>(), queued = "not-array" }))
            && VerifyQueue.HasValidStructure(JsonSerializer.SerializeToElement(new { available = true, slots = Array.Empty<object>(), counts = new { queued = 0 } })),
            "VerifyQueue freshness & structure checks cleanly separate Fresh, Delayed, Stale, malformed payloads, and legacy no-timestamp fixtures");

        // 2. Confirmed v5 -> Stale (>120s), transient timeouts, 503, bad JSON, unavailable, and monitor disconnect:
        //    0 legacy fallbacks, 0 Verify slot leaks into primary workspace, controls strictly disabled while stale/unavailable.
        using var handler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = pobKey, name = "POB", projectPath = pobPath, mode = "direct", pending = 1, running = true, recorded = 100, legacyTasks = 0 },
                new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 1, running = true, recorded = 10, legacyTasks = 0 },
                new { key = headlessKey, name = "POB_Headless", projectPath = headlessPath, mode = "direct", pending = 1, running = true, recorded = 20, legacyTasks = 0 },
                new { key = headless02Key, name = "POB_Headless_02", projectPath = headless02Path, mode = "direct", pending = 1, running = true, recorded = 5, legacyTasks = 0 },
                new { key = ze01Key, name = "ZE_Host_01", projectPath = ze01Path, mode = "direct", pending = 1, running = true, recorded = 8, legacyTasks = 0 },
                new { key = ze02Key, name = "ZE_Host_02", projectPath = ze02Path, mode = "direct", pending = 1, running = true, recorded = 4, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = BuildV5Overview(nowUnix - 5, nowUnix - 5),
        };
        // Give each slot view its exact projectKey so ProjectViewAsync passes validation.
        JsonElement ActiveSlotView(string key) => JsonSerializer.SerializeToElement(new
        {
            projectKey = key,
            requestId = new string('a', 32),
            observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            headline = "执行中",
            tone = "running",
            task = "Slot Work",
            queuedCount = 1,
            elapsed = "0:40",
            resourceRecovery = new { primary = new { action = "stop", label = "停止并收尾" } },
        });
        foreach (var slotKey in new[] { guiKey, headlessKey, headless02Key, ze01Key, ze02Key })
            handler.ProjectViews[slotKey] = ActiveSlotView(slotKey);

        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        var area = new Rectangle(-30000, -30000, 1920, 1080);
        form.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        form.Show();
        Pump(form.SetDetailsAsync(true));
        Pump(form.RefreshViewAsync());

        var controls = AllControls(form).ToArray();
        var board = controls.OfType<RouterVerifyBoard>().Single();
        var activeGrid = controls.OfType<RouterGrid>().Single(g => g.AccessibleName == "当前项目任务");
        var overviewMenuBtn = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "主工作区操作");
        var legacyFallbacks = 0;
        var slotLeaks = 0;

        void AssertZeroLeakAndV5Intact(string stage)
        {
            if (form.VerifySupport != VerifySupportState.Supported || !board.Visible)
                legacyFallbacks++;
            if (activeGrid.Visible)
            {
                var leaked = activeGrid.Rows.Cast<System.Windows.Forms.DataGridViewRow>()
                    .Any(r => r.Cells[0].Tag is string k && (k == guiKey || k == headlessKey || k == headless02Key || k == ze01Key || k == ze02Key));
                if (leaked) slotLeaks++;
            }
            if (form.PrimaryProjectKey is var pk && (pk == guiKey || pk == headlessKey || pk == headless02Key || pk == ze01Key || pk == ze02Key))
                slotLeaks++;
            Check(legacyFallbacks == 0 && slotLeaks == 0,
                $"Stage [{stage}]: expected 0 legacy fallbacks ({legacyFallbacks}) and 0 Verify slot leaks ({slotLeaks}), support={form.VerifySupport}, boardVisible={board.Visible}");
        }

        AssertZeroLeakAndV5Intact("initial-fresh");
        Check(form.VerifyObservation == VerifyObservationState.Fresh && overviewMenuBtn.Enabled,
            "Fresh confirmed v5 enables primary workspace actions when pinned in details");

        // Stale overview (>120s): keep v5 board, 0 leaks, show stale banner, disable controls.
        handler.VerifyOverviewPayload = BuildV5Overview(nowUnix - 180, nowUnix - 180);
        Pump(form.RefreshViewAsync());
        AssertZeroLeakAndV5Intact("stale-180s");
        Check(form.VerifyObservation == VerifyObservationState.Stale
            && board.Model.Slots.Count == 3
            && form.FreshnessText.Contains("过期")
            && form.VerifyQueueCount is null
            && !overviewMenuBtn.Enabled,
            "Stale overview (>120s) keeps v5 board and slot ownership, displays stale indicator, and disables controls");

        // Delayed overview (90s): keep v5 board, show delayed indicator.
        handler.VerifyOverviewPayload = BuildV5Overview(nowUnix - 90, nowUnix - 90);
        Pump(form.RefreshViewAsync());
        AssertZeroLeakAndV5Intact("delayed-90s");
        Check(form.VerifyObservation == VerifyObservationState.Delayed && form.FreshnessText.Contains("延迟"),
            "Delayed overview (60-120s) keeps v5 board and displays delayed indicator");

        // Transient Verify overview failures: timeout, 503, corrupt JSON, available=false, bare {available:true}, slots:1, and full disconnect -> 0 legacy fallbacks, 0 leaks.
        foreach (var mode in new[] { "timeout", "503", "bad_json", "unavailable", "bare_available", "bad_slots_type" })
        {
            handler.VerifyOverviewFailureMode = mode;
            Pump(form.RefreshViewAsync());
            AssertZeroLeakAndV5Intact("verify-" + mode);
            Check(form.VerifyObservation == VerifyObservationState.Unavailable
                && !overviewMenuBtn.Enabled
                && board.Model.Slots.Count == 3,
                $"Verify failure [{mode}] preserves last-good v5 board and disables controls without unlocking or clearing");
        }
        handler.VerifyOverviewFailureMode = "none";

        handler.SimulateConnectionRefused = true;
        Pump(form.RefreshViewAsync());
        AssertZeroLeakAndV5Intact("monitor-disconnect");
        Check(form.VerifyObservation == VerifyObservationState.Unavailable && !overviewMenuBtn.Enabled,
            "Transient monitor disconnect preserves confirmed v5 panel without flashing back to Legacy");

        // Recover to Fresh, then make Direct snapshot stale (>10s) while Verify stays Fresh: Verify panel must NOT be cleared.
        handler.SimulateConnectionRefused = false;
        handler.VerifyOverviewPayload = BuildV5Overview(DateTimeOffset.UtcNow.ToUnixTimeSeconds(), DateTimeOffset.UtcNow.ToUnixTimeSeconds());
        Pump(form.RefreshViewAsync());
        AssertZeroLeakAndV5Intact("recovered");
        Check(form.VerifyObservation == VerifyObservationState.Fresh, "Verify recovers cleanly after transient failures");

        handler.Stale = true;
        Pump(form.RefreshViewAsync());
        AssertZeroLeakAndV5Intact("direct-stale-verify-fresh");
        Check(!form.Snapshot!.IsFresh(DateTimeOffset.UtcNow)
            && form.VerifyObservation == VerifyObservationState.Fresh
            && board.Visible && board.Model.Available && board.Model.Slots.Count == 3
            && !overviewMenuBtn.Enabled,
            "Stale Direct snapshot (>10s) never clears a fresh Verify panel while still gating Direct controls");
        handler.Stale = false;

        // Monitor instance change: locks controls immediately, switches atomically to new v5 instance,
        // and only a new instance without verify-overview enters Legacy.
        handler.HealthInstanceId = new string('8', 32);
        form.ApplySnapshot(form.Snapshot! with { InstanceId = handler.HealthInstanceId });
        Check(form.VerifySupport == VerifySupportState.Supported && !overviewMenuBtn.Enabled,
            "Monitor instance change immediately disables prior controls until the new instance's data is committed");
        Pump(form.RefreshViewAsync());
        AssertZeroLeakAndV5Intact("new-v5-instance-committed");
        Check(form.VerifySupport == VerifySupportState.Supported && overviewMenuBtn.Enabled,
            "Atomic switch to a new v5 monitor instance restores controls once new data is ready");

        handler.HealthInstanceId = new string('9', 32);
        handler.AdvertiseVerifyOverview = false;
        Pump(form.RefreshViewAsync());
        Check(form.VerifySupport == VerifySupportState.Legacy && !board.Visible,
            "Explicit health without verify-overview on a new monitor instance is the only path to Legacy layout");
        form.Close();

        // Single-project mode hides the overview section visually without destroying retained Verify observations/slot registry.
        using var singleModeHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            HealthInstanceId = new string('7', 32),
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = pobKey, name = "POB", projectPath = pobPath, mode = "direct", pending = 1, running = true, recorded = 100, legacyTasks = 0 },
                new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 0, running = false, recorded = 10, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = BuildV5Overview(DateTimeOffset.UtcNow.ToUnixTimeSeconds(), DateTimeOffset.UtcNow.ToUnixTimeSeconds()),
        };
        using var singleModeForm = new RouterMonitorForm(new RouterMonitorClient(singleModeHandler), observe: false, initialProject: pobKey)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        singleModeForm.Show();
        Pump(singleModeForm.RefreshViewAsync());
        Check(singleModeForm.VerifySupport == VerifySupportState.Supported
            && singleModeForm.VerifyObservation == VerifyObservationState.Fresh
            && !singleModeForm.SlotRegistry.IsEmpty
            && singleModeForm.SlotRegistry.ResolveSlotIdForProjectKey(singleModeForm.Snapshot!.Projects, guiKey) == "POB_GUI",
            "Single-project mode preserves global Verify capability and slot registry without destroying observations");
        singleModeForm.Close();

        // 3. Explicit /api/projects workspaceRole="verify" / verifySlotId / workspaceRole="unknown" before first overview arrives:
        //    0 Verify slots or unknown projects leak into primary workspace.
        using var explicitRoleHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            VerifyOverviewFailureMode = "503",
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = pobKey, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 10, legacyTasks = 0, workspaceRole = "workspace", summaryObservedAt = (double)nowUnix, summaryStale = false },
                new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 1, running = true, recorded = 10, legacyTasks = 0, workspaceRole = "verify", verifySlotId = "POB_GUI", summaryObservedAt = (double)nowUnix, summaryStale = false },
                new { key = ze01Key, name = "ZE_Host_01", projectPath = ze01Path, mode = "direct", pending = 1, running = true, recorded = 10, legacyTasks = 0, workspaceRole = "verify", verifySlotId = "ZE_Host_01", summaryObservedAt = (double)nowUnix, summaryStale = false },
                new { key = unknownKey, name = "Unclassified_Slot", projectPath = @"D:\unity\projects\_workspaces\Unclassified_Slot", mode = "direct", pending = 1, running = true, recorded = 10, legacyTasks = 0, workspaceRole = "unknown", summaryObservedAt = (double)nowUnix, summaryStale = true },
            }),
        };
        explicitRoleHandler.ProjectViews[guiKey] = ActiveSlotView(guiKey);
        explicitRoleHandler.ProjectViews[ze01Key] = ActiveSlotView(ze01Key);
        explicitRoleHandler.ProjectViews[unknownKey] = ActiveSlotView(unknownKey);

        using var explicitForm = new RouterMonitorForm(new RouterMonitorClient(explicitRoleHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        explicitForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        explicitForm.Show();
        Pump(explicitForm.RefreshViewAsync());
        var explicitActiveGrid = AllControls(explicitForm).OfType<RouterGrid>().Single(g => g.AccessibleName == "当前项目任务");
        var explicitBoard = AllControls(explicitForm).OfType<RouterVerifyBoard>().Single();
        Check(explicitForm.VerifySupport == VerifySupportState.Supported
            && explicitBoard.Visible
            && explicitForm.PrimaryProjectKey == pobKey
            && !explicitActiveGrid.Visible
            && explicitForm.SlotRegistry.ResolveSlotIdForProjectKey(explicitForm.Snapshot!.Projects, guiKey) == "POB_GUI"
            && explicitForm.SlotRegistry.ResolveSlotIdForProjectKey(explicitForm.Snapshot!.Projects, ze01Key) == "ZE_Host_01",
            "Explicit workspaceRole=verify/verifySlotId prevents Verify slots from leaking into primary workspace even before first overview arrives");
        var resolvedScopeWithoutOverview = VerifyHistory.ResolveScope(explicitForm.Snapshot!, guiKey, explicitForm.SlotRegistry);
        Check(resolvedScopeWithoutOverview.SlotId == "POB_GUI" && resolvedScopeWithoutOverview.ToQueryValue() == "slot:POB_GUI",
            "Explicit verifySlotId resolves Verify history slot scope even when VerifyOverview is temporarily absent");
        explicitForm.Close();

        // 4. Missing POB: primary project stays stable across dynamic recorded/pending ordering changes.
        var alphaKey = new string('a', 64);
        var betaKey = new string('b', 64);
        using var stablePrimaryHandler = new Fixture
        {
            Empty = true,
            EmptyQueue = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = alphaKey, name = "Alpha", projectPath = @"D:\unity\projects\Alpha", mode = "direct", pending = 0, running = false, recorded = 100, legacyTasks = 0 },
                new { key = betaKey, name = "Beta", projectPath = @"D:\unity\projects\Beta", mode = "direct", pending = 0, running = false, recorded = 50, legacyTasks = 0 },
            }),
        };
        using var stableForm = new RouterMonitorForm(new RouterMonitorClient(stablePrimaryHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        stableForm.Show();
        Pump(stableForm.RefreshViewAsync());
        Check(stableForm.PrimaryProjectKey == alphaKey, "Initial primary project without POB picks Alpha");
        stablePrimaryHandler.ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
        {
            new { key = alphaKey, name = "Alpha", projectPath = @"D:\unity\projects\Alpha", mode = "direct", pending = 0, running = false, recorded = 100, legacyTasks = 0 },
            new { key = betaKey, name = "Beta", projectPath = @"D:\unity\projects\Beta", mode = "direct", pending = 5, running = false, recorded = 250, legacyTasks = 0 },
        });
        Pump(stableForm.RefreshViewAsync());
        Check(stableForm.PrimaryProjectKey == alphaKey, "Primary project stays stable without jitter when another non-POB project overtakes recorded/pending counts");
        stableForm.Close();

        // 5. RouterPlugin bounded retention (1-2 transient failures within 60s retain verify summary with delayed indicator, 3rd degrades).
        using var pluginHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            VerifyOverviewPayload = BuildV5Overview(DateTimeOffset.UtcNow.ToUnixTimeSeconds(), DateTimeOffset.UtcNow.ToUnixTimeSeconds()),
        };
        using var plugin = new RouterPlugin(new RouterMonitorClient(pluginHandler));
        var okReading = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
        var okSlots = okReading.Card!.Summary.Single(i => i.LabelKey == "router.verify.slots").Value.Text!;
        Check(okReading.Connected && okSlots.Contains("就绪"), "Initial RouterPlugin Verify summary populates slots text");

        pluginHandler.VerifyOverviewFailureMode = "503";
        var fail1 = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
        var fail1Slots = fail1.Card!.Summary.Single(i => i.LabelKey == "router.verify.slots").Value.Text!;
        var fail2 = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
        var fail2Slots = fail2.Card!.Summary.Single(i => i.LabelKey == "router.verify.slots").Value.Text!;
        var fail3 = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
        var fail3Slots = fail3.Card!.Summary.Single(i => i.LabelKey == "router.verify.slots").Value.Text!;
        Check(fail1Slots.StartsWith(okSlots, StringComparison.Ordinal) && fail1Slots.Contains("延迟")
            && fail2Slots.StartsWith(okSlots, StringComparison.Ordinal) && fail2Slots.Contains("延迟")
            && fail3Slots == "验证池 · 待确认",
            "RouterPlugin retains last-good Verify summary with delayed marker for 1-2 transient failures and degrades cleanly on the 3rd");

        // 6. SnapshotAsync starts /api/verify/overview immediately after /health without waiting serially on /api/projects.
        using var parallelHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            HoldProjects = new(TaskCreationOptions.RunContinuationsAsynchronously),
            VerifyOverviewRequested = new(TaskCreationOptions.RunContinuationsAsynchronously),
        };
        using var parallelClient = new RouterMonitorClient(parallelHandler);
        var snapTask = parallelClient.SnapshotAsync(RouterMonitorClient.AllProjects);
        var overviewStartedWhileProjectsBlocked = parallelHandler.VerifyOverviewRequested.Task.Wait(TimeSpan.FromSeconds(2));
        parallelHandler.HoldProjects.SetResult();
        Pump(snapTask);
        var parallelSnap = snapTask.GetAwaiter().GetResult();
        Check(overviewStartedWhileProjectsBlocked && parallelSnap.VerifyFetchOutcome == VerifyFetchOutcome.Ok,
            "SnapshotAsync starts /api/verify/overview in parallel with /api/projects immediately after /health negotiation");

        // 7. F05: Control confirmation post-dialog re-verification (Verify 503, Verify >120s stale, and instance change during modal -> POST = 0).
        using (var ctrlHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = pobKey, name = "POB", projectPath = pobPath, mode = "direct", pending = 1, running = true, recorded = 100, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = BuildV5Overview(DateTimeOffset.UtcNow.ToUnixTimeSeconds(), DateTimeOffset.UtcNow.ToUnixTimeSeconds()),
        })
        using (var ctrlForm = new RouterMonitorForm(new RouterMonitorClient(ctrlHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            var ctrlClock = DateTimeOffset.UtcNow;
            ctrlForm.NowUtc = () => ctrlClock;
            ctrlForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            ctrlForm.Show();
            Pump(ctrlForm.SetDetailsAsync(true));
            Pump(ctrlForm.RefreshViewAsync());

            // 7a. Verify turns 503 while confirmation dialog is open -> POST = 0.
            var promptEntered = false;
            ctrlClock = ctrlForm.Snapshot!.ReceivedAt.AddMilliseconds(50);
            ctrlForm.ConfirmControlPrompt = _ =>
            {
                promptEntered = true;
                ctrlHandler.VerifyOverviewFailureMode = "503";
                Pump(ctrlForm.RefreshViewAsync());
                return true;
            };
            Pump(ctrlForm.PrimaryControlAsync("cancel"));
            Check(promptEntered && ctrlHandler.Posts == 0, "F05a: Verify 503 during control confirmation aborts control with 0 HTTP POSTs");

            // Recover to fresh (115s old Verify -> Delayed, valid before modal).
            ctrlHandler.VerifyOverviewFailureMode = "none";
            var baseNow = DateTimeOffset.UtcNow;
            ctrlHandler.VerifyOverviewPayload = BuildV5Overview(baseNow.ToUnixTimeSeconds() - 115, baseNow.ToUnixTimeSeconds() - 115);
            ctrlClock = baseNow.AddMilliseconds(200);
            Pump(ctrlForm.RefreshViewAsync());
            ctrlClock = ctrlForm.Snapshot!.ReceivedAt.AddMilliseconds(50);

            // 7b. Verify crosses 120s staleness threshold during confirmation while Direct snapshot stays <10s fresh -> POST = 0.
            promptEntered = false;
            ctrlForm.ConfirmControlPrompt = _ =>
            {
                promptEntered = true;
                ctrlClock = ctrlClock.AddSeconds(7); // Verify age becomes ~122s (>120s), Direct age is ~7s (<10s)
                return true;
            };
            Pump(ctrlForm.PrimaryControlAsync("cancel"));
            Check(promptEntered && ctrlHandler.Posts == 0 && ctrlForm.VerifyObservation == VerifyObservationState.Stale,
                "F05b: Crossing 120s Verify staleness during confirmation aborts control with 0 HTTP POSTs");

            // Recover to fresh.
            baseNow = DateTimeOffset.UtcNow;
            ctrlHandler.VerifyOverviewPayload = BuildV5Overview(baseNow.ToUnixTimeSeconds(), baseNow.ToUnixTimeSeconds());
            ctrlClock = baseNow.AddMilliseconds(200);
            Pump(ctrlForm.RefreshViewAsync());
            ctrlClock = ctrlForm.Snapshot!.ReceivedAt.AddMilliseconds(50);

            // 7c. Monitor instance changes during confirmation -> POST = 0.
            promptEntered = false;
            ctrlForm.ConfirmControlPrompt = _ =>
            {
                promptEntered = true;
                ctrlHandler.HealthInstanceId = new string('6', 32);
                ctrlForm.ApplySnapshot(ctrlForm.Snapshot! with { InstanceId = ctrlHandler.HealthInstanceId });
                return true;
            };
            Pump(ctrlForm.PrimaryControlAsync("cancel"));
            Check(promptEntered && ctrlHandler.Posts == 0, "F05c: Monitor instance change during confirmation aborts control with 0 HTTP POSTs");

            // 7d. Control succeeds when still fresh & bound after confirmation -> POST = 1.
            baseNow = DateTimeOffset.UtcNow;
            ctrlHandler.VerifyOverviewPayload = BuildV5Overview(baseNow.ToUnixTimeSeconds(), baseNow.ToUnixTimeSeconds());
            ctrlClock = baseNow.AddMilliseconds(200);
            Pump(ctrlForm.RefreshViewAsync());
            ctrlClock = ctrlForm.Snapshot!.ReceivedAt.AddMilliseconds(50);
            promptEntered = false;
            ctrlForm.ConfirmControlPrompt = _ => { promptEntered = true; return true; };
            Pump(ctrlForm.PrimaryControlAsync("cancel"));
            Check(promptEntered && ctrlHandler.Posts == 1, "F05d: Fresh and unchanged state after confirmation dispatches control exactly once");
            ctrlForm.Close();
        }

        // 8. F06: Direct-only unconfigured Verify vs confirmed v5 monotonic lock on configured=false.
        Fixture CreateDirectOnlyFixture() => new()
        {
            AdvertiseVerifyOverview = true,
            AdvertiseVerifyHistory = true,
            VerifyOverviewFailureMode = "not_configured",
            VerifyHistoryFailureMode = "not_configured",
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = pobKey, name = "POB", projectPath = pobPath, mode = "direct", pending = 1, running = true, recorded = 10, legacyTasks = 0, workspaceRole = "workspace" },
                new { key = new string('f', 64), name = "POB_Manual", projectPath = @"D:\unity\projects\POB_Manual", mode = "direct", pending = 0, running = false, recorded = 5, legacyTasks = 0, workspaceRole = "workspace" },
            }),
        };

        using (var directOnlyForm = new RouterMonitorForm(new RouterMonitorClient(CreateDirectOnlyFixture()), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            directOnlyForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            directOnlyForm.Show();
            Pump(directOnlyForm.SetDetailsAsync(true));
            Pump(directOnlyForm.RefreshViewAsync());
            var doControls = AllControls(directOnlyForm).ToArray();
            var doBoard = doControls.OfType<RouterVerifyBoard>().Single();
            var doMenu = doControls.OfType<RouterButton>().Single(b => b.AccessibleName == "主工作区操作");
            Check(directOnlyForm.VerifySupport == VerifySupportState.Legacy
                && !doBoard.Visible
                && directOnlyForm.PrimaryProjectKey == pobKey
                && doMenu.Enabled
                && directOnlyForm.RecentCount > 0,
                "F06a: Direct-only host with configured=false keeps primary workspace, Direct controls, and Direct history working");
            Pump(directOnlyForm.SelectProjectAsync(pobKey));
            Check(directOnlyForm.Snapshot?.ProjectKey == pobKey,
                "F06b: Project switching succeeds on Direct-only host when Verify returns configured=false");
            directOnlyForm.Close();
        }

        using (var directOnlyPlugin = new RouterPlugin(new RouterMonitorClient(CreateDirectOnlyFixture())))
        {
            var reading = directOnlyPlugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
            Check(reading.Connected && !reading.Card!.Summary.Any(s => s.LabelKey.StartsWith("router.verify.", StringComparison.Ordinal)),
                "F06c: RouterPlugin omits Verify summary cleanly on Direct-only unconfigured hosts");
        }

        // Once configured v5 is confirmed on an instance, sudden configured=false MUST NOT downgrade to Legacy.
        var lockedHandler = CreateDirectOnlyFixture();
        lockedHandler.VerifyOverviewFailureMode = "none";
        lockedHandler.VerifyHistoryFailureMode = "none";
        lockedHandler.VerifyOverviewPayload = BuildV5Overview(DateTimeOffset.UtcNow.ToUnixTimeSeconds(), DateTimeOffset.UtcNow.ToUnixTimeSeconds());
        lockedHandler.VerifyHistoryResponder = _ => JsonSerializer.SerializeToElement(new
        {
            available = true, total = 0, offset = 0, limit = 20, items = Array.Empty<object>(),
            counts = new { completed = 0, failed = 0, cancelled = 0 }, days = Array.Empty<object>(), groups = Array.Empty<object>(),
        });
        using (var lockedForm = new RouterMonitorForm(new RouterMonitorClient(lockedHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            lockedForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            lockedForm.Show();
            Pump(lockedForm.SetDetailsAsync(true));
            Pump(lockedForm.RefreshViewAsync());
            var lockedBoard = AllControls(lockedForm).OfType<RouterVerifyBoard>().Single();
            var lockedMenu = AllControls(lockedForm).OfType<RouterButton>().Single(b => b.AccessibleName == "主工作区操作");
            Check(lockedForm.VerifySupport == VerifySupportState.Supported && lockedBoard.Visible && lockedMenu.Enabled,
                "Confirmed v5 establishes monotonic configured lock");

            lockedHandler.VerifyOverviewFailureMode = "not_configured";
            lockedHandler.VerifyHistoryFailureMode = "not_configured";
            Pump(lockedForm.RefreshViewAsync(forceHistory: true));
            var lockedHistSummary = AllControls(lockedForm).OfType<System.Windows.Forms.Label>().Single(l => l.AccessibleDescription?.Contains("记录快照") == true);
            Check(lockedForm.VerifySupport == VerifySupportState.Supported
                && lockedForm.VerifyObservation == VerifyObservationState.Unavailable
                && lockedBoard.Visible && lockedBoard.Model.Slots.Count == 3
                && !lockedMenu.Enabled
                && lockedHistSummary.Text.Contains("暂不可用"),
                "F06d: Confirmed v5 never downgrades on sudden configured=false; retains board/slots, locks controls, and rejects verify-history downgrade");
            lockedForm.Close();
        }

        // 9. F08: Catalog summaryStale=true or summaryObservedAt=null triggers bounded direct view/queue/history reads
        //    and never fabricates a fresh UtcNow aggregate observedAt if direct read fails.
        var staleProjKey = new string('a', 64);
        var nullObsKey = new string('b', 64);
        var cleanIdleKey = new string('c', 63) + "1";
        using (var staleCatHandler = new Fixture
        {
            Empty = true,
            EmptyQueue = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = staleProjKey, name = "StaleProj", projectPath = @"D:\unity\projects\StaleProj", mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0, summaryObservedAt = (double)(nowUnix - 60), summaryStale = true },
                new { key = nullObsKey, name = "ColdProj", projectPath = @"D:\unity\projects\ColdProj", mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0, summaryObservedAt = (double?)null, summaryStale = false },
                new { key = cleanIdleKey, name = "CleanIdle", projectPath = @"D:\unity\projects\CleanIdle", mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0, summaryObservedAt = (double)nowUnix, summaryStale = false },
            }),
        })
        {
            staleCatHandler.ProjectViews[staleProjKey] = JsonSerializer.SerializeToElement(new
            {
                projectKey = staleProjKey, requestId = "", observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
                headline = "等待调度", tone = "waiting", task = "—", queuedCount = 3,
            });
            staleCatHandler.ProjectViews[nullObsKey] = JsonSerializer.SerializeToElement(new
            {
                projectKey = nullObsKey, requestId = "", observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
                headline = "等待调度", tone = "waiting", task = "—", queuedCount = 2,
            });
            using var staleCatClient = new RouterMonitorClient(staleCatHandler);
            var catSnap = staleCatClient.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
            var viewQueries = staleCatHandler.Routes.Where(r => r.AbsolutePath == "/api/view").Select(r => r.Query).ToArray();
            Check(catSnap.QueuedCount == 5
                && viewQueries.Any(q => q.Contains(staleProjKey))
                && viewQueries.Any(q => q.Contains(nullObsKey))
                && !viewQueries.Any(q => q.Contains(cleanIdleKey)),
                "F08a: summaryStale=true and summaryObservedAt=null force direct view reads while confirmed idle rows stay skipped");

            staleCatHandler.Routes.Clear();
            _ = staleCatClient.QueueAsync(RouterMonitorClient.AllProjects, 0, limit: 10).GetAwaiter().GetResult();
            var qQueries = staleCatHandler.Routes.Where(r => r.AbsolutePath == "/api/queue").Select(r => r.Query).ToArray();
            Check(qQueries.Any(q => q.Contains(staleProjKey)) && qQueries.Any(q => q.Contains(nullObsKey))
                && !qQueries.Any(q => q.Contains(cleanIdleKey)),
                "F08b: All-project queue includes summaryStale/unobserved rows instead of trusting default pending=0");

            staleCatHandler.Routes.Clear();
            _ = staleCatClient.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 10).GetAwaiter().GetResult();
            var hQueries = staleCatHandler.Routes.Where(r => r.AbsolutePath == "/api/history").Select(r => r.Query).ToArray();
            Check(hQueries.Any(q => q.Contains(staleProjKey)) && hQueries.Any(q => q.Contains(nullObsKey))
                && !hQueries.Any(q => q.Contains(cleanIdleKey)),
                "F08c: All-project history includes summaryStale/unobserved rows instead of trusting default recorded=0");

            // If direct read for a summaryStale row also fails, aggregate must NOT fabricate a fresh UtcNow observedAt.
            staleCatHandler.UnavailableProject = staleProjKey;
            var incompleteSnap = staleCatClient.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
            Check(incompleteSnap.HasIncompleteCatalog && !incompleteSnap.IsFresh(DateTimeOffset.UtcNow)
                && incompleteSnap.QueueObservedAt == 0 && incompleteSnap.QueuedCount == 2,
                "F08d: Failed direct read on summaryStale row preserves healthy peers and marks aggregate unconfirmed instead of fabricating fresh UtcNow");
        }

        // 10. F12: Hidden project reset (_snapshot = null) MUST NOT bypass instance-switch detection,
        //     and switching to a new v5 instance whose first overview fails must not leak prior instance's board model.
        using (var hideSwitchHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            HealthInstanceId = new string('1', 32),
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = pobKey, name = "POB", projectPath = pobPath, mode = "direct", pending = 1, running = true, recorded = 50, legacyTasks = 0 },
                new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 0, running = false, recorded = 10, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = BuildV5Overview(DateTimeOffset.UtcNow.ToUnixTimeSeconds(), DateTimeOffset.UtcNow.ToUnixTimeSeconds()),
        })
        using (var hideSwitchForm = new RouterMonitorForm(new RouterMonitorClient(hideSwitchHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            hideSwitchForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            hideSwitchForm.Show();
            Pump(hideSwitchForm.RefreshViewAsync());
            Pump(hideSwitchForm.SelectProjectAsync(pobKey));
            // Invalidate overview reuse by advancing snapshot age before hiding and calling PrepareOverview -> ResetObservedProject (_snapshot = null).
            hideSwitchForm.ApplySnapshot(hideSwitchForm.Snapshot! with { ReceivedAt = DateTimeOffset.UtcNow.AddSeconds(-30) });
            hideSwitchForm.Hide();
            hideSwitchForm.PrepareOverview();
            Check(hideSwitchForm.Snapshot is null, "PrepareOverview reset cleared _snapshot to null after un-reusable filtered state");

            // Connect to a NEW v5 instance whose first overview fails -> must NOT display prior instance's slots/tasks.
            hideSwitchHandler.HealthInstanceId = new string('2', 32);
            hideSwitchHandler.VerifyOverviewFailureMode = "503";
            hideSwitchForm.Show();
            Pump(hideSwitchForm.RefreshViewAsync());
            var hsBoard = AllControls(hideSwitchForm).OfType<RouterVerifyBoard>().Single();
            Check(hideSwitchForm.VerifySupport == VerifySupportState.Supported
                && hideSwitchForm.VerifyObservation == VerifyObservationState.Unavailable
                && hsBoard.Model.Slots.Count == 0 && hideSwitchForm.SlotRegistry.IsEmpty,
                "F12a: Switching to a new v5 instance after hidden reset does not leak prior instance's board model or slots on initial 503");

            // Reset again and switch to a Legacy instance -> must cleanly leave Supported and enter Legacy.
            hideSwitchHandler.VerifyOverviewFailureMode = "none";
            Pump(hideSwitchForm.RefreshViewAsync());
            Pump(hideSwitchForm.SelectProjectAsync(pobKey));
            hideSwitchForm.ApplySnapshot(hideSwitchForm.Snapshot! with { ReceivedAt = DateTimeOffset.UtcNow.AddSeconds(-30) });
            hideSwitchForm.Hide();
            hideSwitchForm.PrepareOverview();
            hideSwitchHandler.HealthInstanceId = new string('3', 32);
            hideSwitchHandler.AdvertiseVerifyOverview = false;
            hideSwitchForm.Show();
            Pump(hideSwitchForm.RefreshViewAsync());
            Check(hideSwitchForm.VerifySupport == VerifySupportState.Legacy && !hsBoard.Visible && hideSwitchForm.SlotRegistry.IsEmpty,
                "F12b: Hidden reset (_snapshot=null) still detects switch from v5 instance A to Legacy instance B and clears A's state");
            hideSwitchForm.Close();
        }

        // 11. F22: RouterPlugin slow failing request that starts at 59s and finishes at 62s MUST NOT retain old Verify summary.
        var pluginBase = DateTimeOffset.UtcNow;
        var pluginClock = pluginBase.AddMilliseconds(500);
        using (var slowFailHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            VerifyOverviewPayload = BuildV5Overview(pluginBase.ToUnixTimeSeconds(), pluginBase.ToUnixTimeSeconds()),
        })
        using (var timedPlugin = new RouterPlugin(new RouterMonitorClient(slowFailHandler), () => pluginClock))
        {
            var initialCard = timedPlugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
            Check(initialCard.Connected && initialCard.Card!.Summary.Single(s => s.LabelKey == "router.verify.slots").Value.Text!.Contains("就绪"),
                "F22 setup: initial Verify summary recorded at t=0s");

            // Advance to t=59s before starting request; request hangs 3s and fails at t=62s (> 60s hold window).
            pluginClock = pluginClock.AddSeconds(59);
            slowFailHandler.SimulateProjectsTimeout = true;
            slowFailHandler.OnRequest = uri =>
            {
                if (uri.AbsolutePath == "/api/projects") pluginClock = pluginClock.AddSeconds(3);
            };
            var expiredReading = timedPlugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
            var slotsAfterExpiry = expiredReading.Card!.Summary.Single(s => s.LabelKey == "router.verify.slots").Value.Text!;
            Check(!expiredReading.Connected
                && slotsAfterExpiry == "验证池 · 待确认"
                && !expiredReading.Card.Summary.Any(s => s.LabelKey == "router.verify.queued"),
                "F22: Slow failure initiated at 59s and completed at 62s evaluates hold window at failure completion time and drops stale retained counts");
        }
    }

    private static Fixture CreateFourPrimaryProjectsVerifyFixture()
    {
        var p5Key = new string('e', 64);
        var manualKey = new string('f', 64);
        var toolsKey = new string('b', 64);
        var slot01Key = new string('1', 64);
        var slot02Key = new string('2', 64);
        var handler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            QueuePriorities = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = @"D:\unity\projects\POB", mode = "direct", pending = 2, running = true, recorded = 597, legacyTasks = 0 },
                new { key = p5Key, name = "ZGSProject_5", projectPath = @"D:\unity\projects\ZGSProject_5", mode = "direct", pending = 1, running = true, recorded = 180, legacyTasks = 0 },
                new { key = manualKey, name = "POB_Manual", projectPath = @"D:\unity\projects\POB_Manual", mode = "direct", pending = 1, running = true, recorded = 64, legacyTasks = 0 },
                new { key = toolsKey, name = "Tools_Hub", projectPath = @"D:\unity\projects\Tools_Hub", mode = "direct", pending = 2, running = false, recorded = 24, legacyTasks = 0 },
                new { key = slot01Key, name = "POB_Verify_01", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_01", mode = "direct", pending = 0, running = false, recorded = 42, legacyTasks = 0 },
                new { key = slot02Key, name = "POB_Verify_02", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_02", mode = "direct", pending = 1, running = true, recorded = 38, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = SampleVerifyOverview(blocked: 0, queued: 2, active: 1, completed: 14),
        };
        handler.ProjectViews[p5Key] = SecondActiveProject("2:46");
        handler.ProjectViews[manualKey] = JsonSerializer.SerializeToElement(new
        {
            projectKey = manualKey,
            requestId = new string('f', 32),
            observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            headline = "编译中",
            tone = "running",
            task = "核心战斗脚本编译复核",
            queuedCount = 1,
            elapsed = "0:34",
            progressClock = "本次观察 0:11",
        });
        handler.ProjectViews[toolsKey] = JsonSerializer.SerializeToElement(new
        {
            projectKey = toolsKey,
            requestId = "",
            observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            headline = "等待调度",
            tone = "waiting",
            task = "—",
            queuedCount = 2,
            elapsed = "",
            progressClock = "",
        });
        handler.ProjectViews[slot02Key] = JsonSerializer.SerializeToElement(new
        {
            projectKey = slot02Key,
            requestId = new string('2', 32),
            observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            headline = "执行中",
            tone = "running",
            task = "战斗 HUD 布局修复",
            queuedCount = 1,
            elapsed = "1:24",
            progressClock = "本次观察 0:14",
        });
        return handler;
    }
}
