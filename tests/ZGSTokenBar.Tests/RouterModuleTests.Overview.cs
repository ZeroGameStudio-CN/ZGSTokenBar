using System.Diagnostics;
using System.Drawing;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Host;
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

        // Plugin mini-card publishes verify summary fields within the 8-item Host contract and promotes idle blocked state to attention.
        var plugin = new RouterPlugin(new RouterMonitorClient(handler));
        try
        {
            var runningCard = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(PluginValidation.ValidateSnapshot(plugin.Manifest, runningCard).Count == 0
                && runningCard.MiniCards.Single().Summary.Count == 8,
                "RouterPlugin verify pool card satisfies PluginValidation summary-item limit (<= 8)");
            var runningSummary = runningCard.MiniCards.Single().Summary.ToDictionary(item => item.LabelKey);
            Check(runningSummary["router.verify.slots"].Value.Text == "1/3 就绪 · 1 验证 · 1 待清"
                && runningSummary["router.verify.queued"].Value.Integer == 2
                && runningSummary["router.verify.queued"].Status == "running",
                "RouterPlugin attaches verify pool summary metrics when available");

            var hostRoot = Path.Combine(Path.GetTempPath(), "router-verify-host-" + Guid.NewGuid().ToString("N"));
            var hostPlugin = new RouterPlugin(new RouterMonitorClient(handler));
            var verifyHost = new ZgsTokenBarHost([hostPlugin], new EffectiveProfile(1, "test", [],
                [new ProfilePlugin(RouterPlugin.Id, "1.0.0", true, 0, new Dictionary<string, JsonElement>())]),
                "test", hostRoot, persistProfileState: false);
            try
            {
                verifyHost.StartAsync(default).AsTask().GetAwaiter().GetResult();
                verifyHost.Publish(runningCard);
                var published = verifyHost.Snapshot(true).Plugins.Single();
                Check(published.Health.Code == PluginHealthCode.Current && published.Cards is { Count: 1 },
                    "ZgsTokenBarHost accepts RouterPlugin verify pool snapshot without InvalidContribution");
            }
            finally
            {
                verifyHost.DisposeAsync().AsTask().GetAwaiter().GetResult();
                if (Directory.Exists(hostRoot)) Directory.Delete(hostRoot, recursive: true);
            }

            handler.Empty = true;
            handler.VerifyOverviewPayload = SampleVerifyOverview(blocked: 1, queued: 0, active: 0);
            var blockedCard = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(PluginValidation.ValidateSnapshot(plugin.Manifest, blockedCard).Count == 0,
                "Blocked verify pool card passes PluginValidation cleanly");
            var blockedSummary = blockedCard.MiniCards.Single().Summary.ToDictionary(item => item.LabelKey);
            Check(blockedSummary["router.state"].Status == "attention"
                && blockedSummary["router.phase"].Value.Text == "验证阻塞 1"
                && blockedSummary["router.verify.queued"].Status == "attention",
                "Idle Router card surfaces verify pool blocked items as attention");
        }
        finally { plugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }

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
            Check(!board.Model.Available && board.DesiredLogicalHeight < 80
                && !board.Visible && form.RecentCount == 0,
                $"Unavailable state resets Verify Board to compact offline indicator cleanly (scale={scale})");
            form.Close();
        }

        handler.ProjectViews[slot02Key] = SecondActiveProject("0:42");
        CheckShortOverview(handler, fourProjects: false);
        CheckAdditionalOverviewStates(captureDirectory);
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
        Check(form.Height < quiet.Height && form.Bottom == quiet.Bottom && form.VerifyQueueCount is null
            && form.WorkspaceStatus == "状态未确认" && form.RecentCount == 0, "Offline is compact, anchored and never reported as idle");
        if (directory is not null) Save(form, Path.Combine(directory, "router-offline.png"));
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
