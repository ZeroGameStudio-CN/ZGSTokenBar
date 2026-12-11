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

    private static void VerifyPoolOverview()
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
            && slot2Tip.Contains("当前任务：HUD 修复") && slot2Tip.Contains("验测中") && slot2Tip.Contains("pro1 · HUD 修复")
            && RouterVerifyOverviewModel.SlotTooltip(model.Slots[2]).Contains("TestAsset.asset")
            && summaryTip.Contains("105116") && summaryTip.Contains("背包排序校验（排队中")
            && summaryTip.Contains("近期记录：") && summaryTip.Contains("仅验 · 02") && summaryTip.Contains("cs:20178 · 01"),
            "RouterVerifyOverviewModel parses slots, distinct accents, Chinese phases, active task bindings and recent history");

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
        handler.ProjectViews[slot02Key] = SecondActiveProject("0:42");
        handler.VerifyOverviewPayload = SampleVerifyOverview(blocked: 0, queued: 2, active: 1, completed: 5);
        foreach (var scale in new[] { 1f, 1.5f })
        {
            using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
            { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
            var area = new Rectangle(0, 0, (int)(1440 * scale), (int)(1000 * scale));
            form.ConfigureFor(new Rectangle(400, area.Bottom, 48, 44), false, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            Check(form.ActiveTab == RouterMonitorTab.Overview, $"Default Router panel opens on Overview tab (scale={scale})");
            form.Show();
            Pump(form.RefreshViewAsync());
            var board = AllControls(form).OfType<RouterVerifyBoard>().Single();
            var recent = AllControls(form).OfType<RouterRecentFeed>().Single();
            var detailsTab = AllControls(form).OfType<RouterButton>().Single(b => b.AccessibleName == "切换视图 队列与历史");
            Check(detailsTab.Text == "队列与历史" && detailsTab.BadgeText.Length > 0 && detailsTab.BadgeText.All(char.IsDigit),
                $"Queue & History tab displays queued count as a separate badge chip (scale={scale})");
            Check(board.Visible && board.Model.Available && board.Model.Slots.Count == 4
                && board.ExpandedSlotId is null && board.Width > 200 && board.Height > 120
                && board.AccessibleDescription!.Contains("验证池 1/3 就绪 · 1 待机 · 1 验证 · 1 待清")
                && recent.Visible && recent.Items.Count == 2,
                $"Overview tab renders 4-row Verify Board collapsed and Recent Feed cleanly (scale={scale})");

            // Paint board so hit regions are populated.
            using (var bmp = new Bitmap(board.Width, board.Height))
                board.DrawToBitmap(bmp, board.ClientRectangle);
            var slot01Bounds = board.GetSlotRowBounds("POB_Verify_01");
            var slot02Bounds = board.GetSlotRowBounds("POB_Verify_02");
            Check(!slot01Bounds.IsEmpty && !slot02Bounds.IsEmpty, $"Slot row hit regions are populated (scale={scale})");

            typeof(RouterVerifyBoard).GetMethod("OnMouseMove", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
                .Invoke(board, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.None, 0, (int)(slot01Bounds.X + 20), (int)(slot01Bounds.Y + slot01Bounds.Height / 2), 0)]);
            Check(board.PointerTooltip.Contains("POB_Verify_01") && board.PointerTooltip.Contains("cs:20154")
                && board.Cursor == System.Windows.Forms.Cursors.Hand,
                $"Hovering a Verify Board slot row surfaces exact slot tooltip and hand cursor (scale={scale})");

            // Clicking a slot row expands in-place WITHOUT jumping tabs or changing selected project.
            var collapsedLogical = board.DesiredLogicalHeight;
            typeof(RouterVerifyBoard).GetMethod("OnMouseClick", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
                .Invoke(board, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.Left, 1, (int)(slot02Bounds.X + 20), (int)(slot02Bounds.Y + slot02Bounds.Height / 2), 0)]);
            System.Windows.Forms.Application.DoEvents();
            Check(board.ExpandedSlotId == "POB_Verify_02"
                && board.DesiredLogicalHeight > collapsedLogical
                && form.ActiveTab == RouterMonitorTab.Overview
                && form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects,
                $"Clicking a slot row toggles in-place accordion drawer without leaving Overview (scale={scale})");

            // Repaint expanded board so drawer action button hit region is populated, then click explicit drilldown link.
            form.PerformLayout();
            using (var bmp = new Bitmap(board.Width, Math.Max(1, board.Height)))
                board.DrawToBitmap(bmp, board.ClientRectangle);
            var actionBounds = board.GetExpandedActionBounds();
            Check(!actionBounds.IsEmpty, $"Expanded drawer exposes explicit queue/history drilldown button (scale={scale})");

            RouterVerifySlotView? inspectedSlot = null;
            board.InspectSlotQueueRequested += (_, s) => inspectedSlot = s;
            typeof(RouterVerifyBoard).GetMethod("OnMouseClick", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
                .Invoke(board, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.Left, 1, (int)(actionBounds.X + actionBounds.Width / 2), (int)(actionBounds.Y + actionBounds.Height / 2), 0)]);
            var waitSwitch = Stopwatch.StartNew();
            while ((form.ActiveTab != RouterMonitorTab.QueueAndHistory || form.Snapshot?.ProjectKey != slot02Key)
                && waitSwitch.Elapsed < TimeSpan.FromSeconds(4))
            {
                System.Windows.Forms.Application.DoEvents();
                Thread.Sleep(5);
            }
            Check(inspectedSlot is { SlotId: "POB_Verify_02" }
                && form.ActiveTab == RouterMonitorTab.QueueAndHistory
                && form.Snapshot?.ProjectKey == slot02Key,
                $"Clicking drawer drilldown switches cleanly to Queue & History filtered to POB_Verify_02 (scale={scale})");

            // Switching back to Overview restores global AllProjects scope.
            Pump(form.SelectTabAsync(RouterMonitorTab.Overview));
            Check(form.ActiveTab == RouterMonitorTab.Overview
                && form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects,
                $"Returning to Overview restores global AllProjects view cleanly (scale={scale})");

            // Recent feed explicit "查看全部历史 →" link switches cleanly to Queue & History.
            using (var rBmp = new Bitmap(recent.Width, Math.Max(1, recent.Height)))
                recent.DrawToBitmap(rBmp, recent.ClientRectangle);
            var viewAllBounds = recent.ViewAllLinkBounds;
            Check(!viewAllBounds.IsEmpty, $"Recent feed exposes View All History link (scale={scale})");
            typeof(RouterRecentFeed).GetMethod("OnMouseClick", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
                .Invoke(recent, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.Left, 1, (int)(viewAllBounds.X + viewAllBounds.Width / 2), (int)(viewAllBounds.Y + viewAllBounds.Height / 2), 0)]);
            waitSwitch.Restart();
            while (form.ActiveTab != RouterMonitorTab.QueueAndHistory && waitSwitch.Elapsed < TimeSpan.FromSeconds(4))
            {
                System.Windows.Forms.Application.DoEvents();
                Thread.Sleep(5);
            }
            Check(form.ActiveTab == RouterMonitorTab.QueueAndHistory,
                $"Clicking Recent Feed View All History link switches to Queue & History tab (scale={scale})");

            Pump(form.SelectTabAsync(RouterMonitorTab.Overview));
            form.ApplyUnavailable("当前状态读取超时");
            Check(!board.Model.Available && board.ExpandedSlotId is null && board.DesiredLogicalHeight < 80
                && detailsTab.BadgeText.Length == 0,
                $"Unavailable state resets Verify Board to compact offline indicator cleanly (scale={scale})");
            form.Close();
        }

        // P0 short-screen regression: headless 1024x768 CI runners at 1.5x DPI with an expanded drawer
        // must preserve >= 40px Recent Feed height and keep the drawer action button inside the board bounds.
        using (var shortForm = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            var shortArea = new Rectangle(0, 0, 1024, 728);
            shortForm.ConfigureFor(new Rectangle(400, shortArea.Bottom, 48, 44), false, 1.5f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), shortArea);
            shortForm.Show();
            Pump(shortForm.RefreshViewAsync());
            var shortBoard = AllControls(shortForm).OfType<RouterVerifyBoard>().Single();
            var shortRecent = AllControls(shortForm).OfType<RouterRecentFeed>().Single();
            shortBoard.ToggleSlot("POB_Verify_02");
            shortForm.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            Check(shortRecent.Visible && shortRecent.Height >= 40,
                $"Short-screen 1024x728 @ 1.5x retains Recent Feed height >= 40 after expanding drawer (actual={shortRecent.Height})");
            using (var rBmp = new Bitmap(shortRecent.Width, shortRecent.Height))
                shortRecent.DrawToBitmap(rBmp, shortRecent.ClientRectangle);
            using (var bBmp = new Bitmap(shortBoard.Width, shortBoard.Height))
                shortBoard.DrawToBitmap(bBmp, shortBoard.ClientRectangle);
            var shortAction = shortBoard.GetExpandedActionBounds();
            Check(!shortAction.IsEmpty && shortAction.Bottom <= shortBoard.Height,
                $"Short-screen 1024x728 @ 1.5x keeps expanded POB_Verify_02 drawer inside board bounds (bottom={shortAction.Bottom:0.##}, boardHeight={shortBoard.Height})");

            // Also verify the bottom-most slot fits without clipping when expanded on short screens.
            shortBoard.ToggleSlot("POB_Verify_04");
            shortForm.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            using (var bBmp4 = new Bitmap(shortBoard.Width, shortBoard.Height))
                shortBoard.DrawToBitmap(bBmp4, shortBoard.ClientRectangle);
            var shortAction4 = shortBoard.GetExpandedActionBounds();
            Check(shortRecent.Height >= 48 && !shortAction4.IsEmpty && shortAction4.Bottom <= shortBoard.ClientSize.Height,
                $"Short-screen 1024x728 @ 1.5x keeps expanded POB_Verify_04 drawer inside board bounds (recentH={shortRecent.Height}, bottom={shortAction4.Bottom:0.##}, boardHeight={shortBoard.ClientSize.Height})");
            shortForm.Close();
        }

        // Dedicated regression: 1024x728 @ 1.5x with 4 primary projects (_primaryLogicalHeight == 162)
        // must keep ALL 4 verify slots, expanded drawer and action button inside _verifyBoard.ClientSize.Height
        // AND keep Recent Feed visible (>= 48px and >= 1 rendered row) for BOTH POB_Verify_02 and POB_Verify_04 expanded.
        using (var fourProjHandler = CreateFourPrimaryProjectsVerifyFixture())
        using (var fourProjForm = new RouterMonitorForm(new RouterMonitorClient(fourProjHandler), observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            var shortArea = new Rectangle(0, 0, 1024, 728);
            fourProjForm.ConfigureFor(new Rectangle(400, shortArea.Bottom, 48, 44), true, 1.5f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), shortArea);
            fourProjForm.Show();
            Pump(fourProjForm.RefreshViewAsync());
            var activeGrid = AllControls(fourProjForm).OfType<RouterGrid>().Single(g => g.AccessibleName == "当前项目任务");
            Check(activeGrid.Visible && activeGrid.RowCount == 4,
                $"4-primary-project short-screen fixture populates 4 primary project rows (actual={activeGrid.RowCount})");
            var board = AllControls(fourProjForm).OfType<RouterVerifyBoard>().Single();
            var recent = AllControls(fourProjForm).OfType<RouterRecentFeed>().Single();

            foreach (var expandedSlot in new[] { "POB_Verify_02", "POB_Verify_04" })
            {
                board.ToggleSlot(expandedSlot);
                fourProjForm.PerformLayout();
                System.Windows.Forms.Application.DoEvents();
                Check(board.ExpandedSlotId == expandedSlot, $"Slot {expandedSlot} expanded on 4-project short screen");
                using (var rBmp = new Bitmap(Math.Max(1, recent.Width), Math.Max(1, recent.Height)))
                    recent.DrawToBitmap(rBmp, recent.ClientRectangle);
                using (var bBmp = new Bitmap(Math.Max(1, board.Width), Math.Max(1, board.Height)))
                    board.DrawToBitmap(bBmp, board.ClientRectangle);

                var lastSlot = board.GetSlotRowBounds("POB_Verify_04");
                var drawer = board.GetExpandedDrawerBounds();
                var action = board.GetExpandedActionBounds();
                Check(!lastSlot.IsEmpty && lastSlot.Bottom <= board.ClientSize.Height,
                    $"4-project 1024x728 @ 1.5x ({expandedSlot} expanded): slot 04 bottom ({lastSlot.Bottom:0.##}) <= board ClientSize.Height ({board.ClientSize.Height})");
                Check(!drawer.IsEmpty && drawer.Bottom <= board.ClientSize.Height,
                    $"4-project 1024x728 @ 1.5x ({expandedSlot} expanded): drawer bottom ({drawer.Bottom:0.##}) <= board ClientSize.Height ({board.ClientSize.Height})");
                Check(!action.IsEmpty && action.Bottom <= board.ClientSize.Height && action.Bottom <= drawer.Bottom,
                    $"4-project 1024x728 @ 1.5x ({expandedSlot} expanded): action button bottom ({action.Bottom:0.##}) <= drawer ({drawer.Bottom:0.##}) and board ({board.ClientSize.Height})");
                Check(recent.Visible && recent.Height >= 48 && recent.VisibleRowCount >= 1,
                    $"4-project 1024x728 @ 1.5x ({expandedSlot} expanded): Recent Feed remains visible with >= 1 row (height={recent.Height}, rows={recent.VisibleRowCount})");
            }
            fourProjForm.Close();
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
