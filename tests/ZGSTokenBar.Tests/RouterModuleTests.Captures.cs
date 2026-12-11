using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

internal static partial class RouterModuleTests
{
    internal static void Capture(string directory)
    {
        Directory.CreateDirectory(directory);
        CaptureIcons(directory);
        CaptureHoverAndCloseUp(directory);
        DailyDurationBreakdown(directory);
        foreach (var dpi in new[] { 96, 144, 192 })
        {
            using var form = new RouterMonitorForm(new RouterMonitorClient(new Fixture()), observe: false, initialProject: Fixture.Project)
            { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
            form.SetPinned(true);
            Check(!form.ShowInTaskbar && form.FormBorderStyle == System.Windows.Forms.FormBorderStyle.None, "Anchored popup has no independent window chrome");
            var scale = dpi / 96f;
            form.ConfigureFor(new Rectangle(400, (int)(600 * scale), 48, 44), true, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new Rectangle(0, 0, (int)(1280 * scale), (int)(800 * scale)));
            form.Show();
            form.RefreshViewAsync().GetAwaiter().GetResult();
            form.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            var taskTitle = AllControls(form).OfType<System.Windows.Forms.Label>().Single(label => label.Text == "Boot To Base · Then Verify Scenario");
            Check(System.Windows.Forms.TextRenderer.MeasureText(taskTitle.Text, taskTitle.Font).Width < taskTitle.ClientSize.Width
                && taskTitle.AccessibleDescription!.Contains("DesktopAspectLockTemporaryVerification"), $"Readable current task retains the original identity at {dpi} DPI");
            Check(AllControls(form).OfType<System.Windows.Forms.Label>().Any(label => label.Text.StartsWith("来源   pro2")
                && label.AccessibleDescription!.Length > label.Text.Length), "Source has its own line and a complete accessible description");
            var metrics = AllControls(form).OfType<System.Windows.Forms.Label>().Single(label => label.Text.StartsWith("用时 "));
            Check(metrics.Visible && System.Windows.Forms.TextRenderer.MeasureText(metrics.Text, metrics.Font).Width <= metrics.Width
                && metrics.Height >= metrics.Font.Height && metrics.Parent!.ClientRectangle.Contains(metrics.Bounds),
                $"Current execution timings remain visible at {dpi} DPI: {metrics.Bounds}, parent {metrics.Parent!.ClientSize}, text {metrics.Text}");
            var close = AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "收起弹层");
            var closePosition = form.PointToClient(close.PointToScreen(Point.Empty));
            Check(closePosition.X + close.Width <= form.ClientSize.Width, $"Header controls fit popup at {dpi} DPI");

            form.HistoryAsync().GetAwaiter().GetResult();
            form.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            var grid = AllControls(form).OfType<System.Windows.Forms.DataGridView>().Single(g => g.Columns.Count == 6);
            Check(grid.Columns.Cast<System.Windows.Forms.DataGridViewColumn>().Sum(c => c.Width) <= grid.ClientSize.Width,
                $"History columns fit native popup at {dpi} DPI: client {grid.ClientSize.Width}, columns {grid.Columns.Cast<System.Windows.Forms.DataGridViewColumn>().Sum(c => c.Width)}");
            var gridPosition = form.PointToClient(grid.PointToScreen(Point.Empty));
            Check(gridPosition.X + grid.Width <= form.ClientSize.Width, $"History viewport fits popup at {dpi} DPI");
            foreach (var table in AllControls(form).OfType<RouterGrid>().Where(table => table.Visible))
            {
                Check(table.Visible && table.ScrollBars == System.Windows.Forms.ScrollBars.None, "Queue and history share one scroll-free page");
                Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(row => row.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                    $"Visible page rows fit without scrolling at {dpi} DPI");
            }
            var sections = AllControls(form).OfType<RouterSurface>().Where(surface => !surface.Input && surface.Visible).ToArray();
            Check(sections.Select(section => section.AccessibleName).SequenceEqual(new[] { "当前", "排队", "历史" }), "Three named sections share one visible popup");
            Check(sections.Zip(sections.Skip(1)).All(pair => pair.First.Bottom < pair.Second.Top), "Current, queue and history have distinct gaps and do not overlap");
            var visibleTables = AllControls(form).OfType<RouterGrid>().Where(table => table.Visible).ToArray();
            Check(visibleTables.Length == 2 && visibleTables.All(table => table.Rows.Count >= 7), $"Taller popup exposes at least seven queue/history rows at {dpi} DPI: "
                + string.Join("; ", visibleTables.Select(table => $"{table.Rows.Count} rows, height {table.ClientSize.Height}, header {table.ColumnHeadersHeight}")));
            if (dpi == 144)
            {
                Save(form, Path.Combine(directory, "router-history-144.png"));

                var todayKey = DateOnly.FromDateTime(DateTime.Now).ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
                using var durationHandler = new Fixture
                {
                    HistoryTotal = 76,
                    FirstSource = "agy · 联机专项复验",
                    HistoryDays =
                    [
                        new
                        {
                            date = todayKey,
                            total = 597,
                            counts = new { completed = 442, failed = 127, cancelled = 28, pending = 0 },
                            durations = new
                            {
                                dispatchedCount = 544,
                                measuredCount = 234,
                                occupiedSeconds = 43891.64,
                                executionSeconds = 24686.7,
                                cleanupSeconds = 19199.6,
                                editorActiveSeconds = 6573.4,
                                routerOverheadSeconds = 28505.6,
                                nonEditorScriptSeconds = 66.8,
                                unmeasuredSeconds = 8745.9,
                                zeroEditorScriptCount = 3,
                            },
                        },
                        new
                        {
                            date = DateOnly.FromDateTime(DateTime.Now).AddDays(-1).ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture),
                            total = 656,
                            counts = new { completed = 528, failed = 113, cancelled = 15, pending = 0 },
                            durations = new
                            {
                                dispatchedCount = 639,
                                measuredCount = 255,
                                occupiedSeconds = 50503.0,
                                executionSeconds = 31483.3,
                                cleanupSeconds = 19019.7,
                                editorActiveSeconds = 7783.2,
                                routerOverheadSeconds = 27342.2,
                                nonEditorScriptSeconds = 0.0,
                                unmeasuredSeconds = 15377.6,
                                zeroEditorScriptCount = 0,
                            },
                        },
                    ],
                };
                using var durationForm = new RouterMonitorForm(new RouterMonitorClient(durationHandler), observe: false, initialProject: Fixture.Project)
                { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
                durationForm.SetPinned(true);
                durationForm.ConfigureFor(new Rectangle(400, (int)(600 * scale), 48, 44), true, scale,
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new Rectangle(0, 0, (int)(1280 * scale), (int)(800 * scale)));
                durationForm.Show();
                Pump(durationForm.RefreshViewAsync());
                Pump(durationForm.HistoryAsync());
                durationForm.PerformLayout();
                System.Windows.Forms.Application.DoEvents();
                var metricsStrip = AllControls(durationForm).OfType<RouterHistoryMetricsStrip>().Single();
                var todayScope = AllControls(durationForm).OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 今日");
                var allScope = AllControls(durationForm).OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 全部");
                Check(todayScope.Selected && !allScope.Selected && metricsStrip.Visible && metricsStrip.Height > 0
                    && metricsStrip.Text.StartsWith("今日 597 条", StringComparison.Ordinal)
                    && metricsStrip.AccessibleDescription!.Contains("Editor 计时    1h50m"),
                    "Metrics strip defaults to today's scoped occupancy and consistent slot duration formatting");
                foreach (var table in AllControls(durationForm).OfType<RouterGrid>().Where(t => t.Visible))
                {
                    Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(r => r.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                        "Duration metrics strip leaves history grid scroll-free");
                    Check(table.Rows[0].Cells.Cast<System.Windows.Forms.DataGridViewCell>()
                        .Any(cell => Equals(cell.Value, "agy · 联机专项复验")),
                        "Portable source labels appear in queue and history");
                }
                Save(durationForm, Path.Combine(directory, "router-durations-144.png"));

                allScope.PerformClick();
                Pump(durationForm.HistoryAsync());
                durationForm.PerformLayout();
                System.Windows.Forms.Application.DoEvents();
                Check(allScope.Selected && !todayScope.Selected && metricsStrip.Visible && metricsStrip.Height > 0
                    && metricsStrip.Text.StartsWith("日均 626.5 条/天", StringComparison.Ordinal)
                    && metricsStrip.AccessibleDescription!.Contains("Editor 计时    3h59m"),
                    "Switching to All scope updates cumulative slot occupancy and unmeasured split");
                foreach (var table in AllControls(durationForm).OfType<RouterGrid>().Where(t => t.Visible))
                    Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(r => r.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                        "All-scope duration metrics strip also leaves history grid scroll-free");
                durationForm.Close();

                var detailedRow = JsonSerializer.SerializeToElement(new
                {
                    id = new string('a', 32),
                    kind = "script",
                    category = "组合脚本",
                    task = "pure-script.py",
                    createdLocal = "2026-11-22T18:00:00+08:00",
                    outcome = "completed",
                    source = "pro1 · 批量验证对话",
                    queueSeconds = 4.2,
                    executionSeconds = 85.4,
                    cleanupSeconds = 3.1,
                    occupiedSeconds = 88.5,
                    editorActiveSeconds = 0.0,
                    routerOverheadSeconds = 4.5,
                    nonEditorScriptSeconds = 84.0,
                    unmeasuredSeconds = 0.0,
                    editorCliSeconds = 0.0,
                    editorCliCallCount = 0,
                    cleanupVerified = true,
                });
                using var detailedDialog = RouterMonitorForm.CreateRecordDialog(detailedRow);
                detailedDialog.StartPosition = System.Windows.Forms.FormStartPosition.Manual;
                detailedDialog.Location = new(-30000, -30000);
                detailedDialog.Show();
                SaveRecordDialog(detailedDialog, Path.Combine(directory, "router-record-durations.png"));
            }

            var tabButtons = AllControls(form).OfType<RouterButton>().Where(button => button.AccessibleName?.StartsWith("切换视图 ") == true).ToArray();
            Check(tabButtons.Length == 2 && tabButtons.Count(button => button.Selected) == 1, "Top bar exposes exactly two clean view tabs");
            var projectPicker = AllControls(form).OfType<RouterCombo>().Single(combo => combo.AccessibleName == "项目筛选");
            Check(projectPicker.Items.Count >= 3 && projectPicker.Items[0]!.ToString()!.StartsWith("全部项目", StringComparison.Ordinal),
                "Queue & History tab offers one unified project dropdown with All Projects first");

            Pump(form.SelectProjectAsync(new string('e', 64)));
            System.Windows.Forms.Application.DoEvents();
            Check(form.Snapshot?.ProjectKey == new string('e', 64) && form.ActiveTab == RouterMonitorTab.QueueAndHistory,
                "Project selector switches cleanly to the exact registered key inside Queue & History");
            Pump(form.SelectProjectAsync(Fixture.Project));
            System.Windows.Forms.Application.DoEvents();
            var first = ((JsonElement)grid.Rows[0].Tag!).GetProperty("id").GetString();
            AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史下一页").PerformClick();
            System.Windows.Forms.Application.DoEvents();
            Check(((JsonElement)grid.Rows[0].Tag!).GetProperty("id").GetString() != first, "Older history remains accessible through paging");
            AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "筛选记录").PerformClick();
            System.Windows.Forms.Application.DoEvents();
            foreach (var table in AllControls(form).OfType<System.Windows.Forms.DataGridView>().Where(table => table.Visible))
                Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(row => row.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                    $"Filter expansion also remains scroll-free at {dpi} DPI");
            if (dpi == 144) Save(form, Path.Combine(directory, "router-filters-144.png"));
            AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "筛选记录").PerformClick();
            form.SetPinned(false);
            form.SetPinned(true);
            form.ApplyUnavailable("合成断线情形：保留原任务和回执，等待重新观察。");
            Check(form.FreshnessText.Contains("未确认"), "Unavailable is not idle");
            if (dpi == 144) Save(form, Path.Combine(directory, "router-unavailable-144.png"));
            form.Close();

            using var all = new RouterMonitorForm(new RouterMonitorClient(TwoActiveProjects()), observe: false)
            { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
            all.ConfigureFor(new Rectangle(400, (int)(600 * scale), 48, 44), true, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new Rectangle(0, 0, (int)(1280 * scale), (int)(800 * scale)));
            all.Show();
            Pump(all.RefreshViewAsync());
            all.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            var current = AllControls(all).OfType<RouterGrid>().Single(table => table.AccessibleName == "当前项目任务");
            Check(current.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Count(row => row.Visible) == 2
                && current.GetRowDisplayRectangle(1, cutOverflow: false).Bottom <= current.ClientSize.Height
                && current.GetCellDisplayRectangle(3, 1, cutOverflow: false).Right <= current.ClientSize.Width,
                $"Both project clocks fit the current section at {dpi} DPI");
            all.Close();

            using var empty = new RouterMonitorForm(new RouterMonitorClient(new Fixture { Empty = true }), observe: false, initialProject: Fixture.Project)
            { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
            empty.SetPinned(true);
            empty.ConfigureFor(new Rectangle(400, (int)(600 * scale), 48, 44), true, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new Rectangle(0, 0, (int)(1280 * scale), (int)(800 * scale)));
            empty.Show(); Pump(empty.RefreshViewAsync());
            empty.PerformLayout(); System.Windows.Forms.Application.DoEvents();
            var emptyHistory = AllControls(empty).OfType<RouterGrid>().Single(table => table.ColumnCount == 6);
            Check(emptyHistory.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(row => row.Height)
                <= emptyHistory.ClientSize.Height - emptyHistory.ColumnHeadersHeight, "History uses whole rows after empty queue compaction");
            empty.Close();
        }

        using var compact = new RouterMonitorForm(new RouterMonitorClient(new Fixture()), observe: false, initialProject: Fixture.Project)
        { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        var smallArea = new Rectangle(0, 0, 1920, 1040);
        compact.ConfigureFor(new Rectangle(400, 980, 48, 44), true, 2,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), smallArea);
        compact.Show(); compact.ConfigureFor(new Rectangle(400, 980, 48, 44), true, 2,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), smallArea);
        Pump(compact.RefreshViewAsync()); System.Windows.Forms.Application.DoEvents();
        Check(smallArea.Contains(compact.Bounds), "Taller popup stays inside a short high-DPI desktop");
        foreach (var table in AllControls(compact).OfType<RouterGrid>().Where(t => t.Visible))
            Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(row => row.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                "Short desktops retain bounded visible pages without scrollbars");
        compact.Close();

        var compactToday = DateOnly.FromDateTime(DateTime.Now).ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        using var compactDurationsHandler = new Fixture
        {
            HistoryDays =
            [
                new
                {
                    date = compactToday,
                    total = 20,
                    counts = new { completed = 18, failed = 2, cancelled = 0, pending = 0 },
                    durations = new
                    {
                        dispatchedCount = 20,
                        measuredCount = 15,
                        occupiedSeconds = 3600.0,
                        executionSeconds = 3000.0,
                        cleanupSeconds = 600.0,
                        editorActiveSeconds = 1800.0,
                        routerOverheadSeconds = 720.0,
                        nonEditorScriptSeconds = 720.0,
                        unmeasuredSeconds = 360.0,
                        zeroEditorScriptCount = 2,
                    },
                },
            ],
        };
        AddSlotDetails(compactDurationsHandler, Fixture.Project, 1_000, [0, 1_800_000], "compact-script.py");
        using var compactDurations = new RouterMonitorForm(new RouterMonitorClient(compactDurationsHandler), observe: false, initialProject: Fixture.Project)
        { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        compactDurations.SetPinned(true);
        compactDurations.ConfigureFor(new Rectangle(400, 980, 48, 44), true, 2,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), smallArea);
        compactDurations.Show();
        compactDurations.ConfigureFor(new Rectangle(400, 980, 48, 44), true, 2,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), smallArea);
        Pump(compactDurations.RefreshViewAsync());
        compactDurations.PerformLayout();
        System.Windows.Forms.Application.DoEvents();
        var compactStrip = AllControls(compactDurations).OfType<RouterHistoryMetricsStrip>().Single();
        Check(compactStrip.DesiredLogicalHeight == 28 && compactStrip.Height <= 57,
            "Compact viewport caps duration strip to single-row logical height");
        foreach (var table in AllControls(compactDurations).OfType<RouterGrid>().Where(t => t.Visible))
            Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(row => row.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                "Compact duration strip retains scroll-free tables at 192 DPI");
        CaptureVerifyPool(directory);
        var compactFilterBtn = AllControls(compactDurations).OfType<RouterButton>().Single(b => b.AccessibleName == "筛选记录");
        compactFilterBtn.PerformClick();
        Pump(compactDurations.HistoryAsync());
        compactDurations.PerformLayout();
        System.Windows.Forms.Application.DoEvents();
        Check(!compactStrip.Visible, "Expanding filters on a compact viewport yields the metrics strip");
        foreach (var table in AllControls(compactDurations).OfType<RouterGrid>().Where(t => t.Visible))
            Check(table.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Sum(row => row.Height) <= table.ClientSize.Height - table.ColumnHeadersHeight,
                "Compact duration strip with filters retains scroll-free tables at 192 DPI");
        compactFilterBtn.PerformClick();
        Pump(compactDurations.HistoryAsync());
        compactDurations.PerformLayout();
        System.Windows.Forms.Application.DoEvents();
        Check(compactStrip.Visible && compactStrip.DesiredLogicalHeight == 28,
            "Collapsing filters on a compact viewport restores the single-row metrics strip");
        compactDurations.Close();
    }

    private static void CaptureVerifyPool(string directory)
    {
        var slot01Key = new string('1', 64);
        var slot02Key = new string('e', 64);
        var today = DateOnly.FromDateTime(DateTime.Now);
        var todayKey = today.ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        var yesterdayKey = today.AddDays(-1).ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        var todayPrefix = today.ToString("MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        using var handler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            QueuePriorities = true,
            RespectDayFilter = true,
            HistoryTaskSamples =
            [
                "ZOS-1324 移动端底部栏适配 · EditMode",
                "战斗 HUD 布局回归校验",
                "角色技能预编 + PlayMode 实测",
                "音频混音器 FadeOut 断言验证",
                "主界面字体图集资源清理检查",
                "背包排序规则边界测试",
            ],
            HistorySourceSamples =
            [
                "pro1 · 战斗 HUD 修复",
                "agy · 移动端适配复验",
                "pro2 · 音频回归排查",
                "codex · 背包系统迭代",
            ],
            HistoryDays =
            [
                new
                {
                    date = todayKey,
                    total = 12,
                    counts = new { completed = 11, failed = 1, cancelled = 0, pending = 0 },
                    durations = new
                    {
                        dispatchedCount = 12,
                        measuredCount = 11,
                        occupiedSeconds = 2160.0,
                        executionSeconds = 1800.0,
                        cleanupSeconds = 360.0,
                        readyToDispatchSeconds = 0.082,
                        readyToDispatchSamples = 4,
                        editorActiveSeconds = 1140.0,
                        routerOverheadSeconds = 540.0,
                        nonEditorScriptSeconds = 420.0,
                        unmeasuredSeconds = 60.0,
                        zeroEditorScriptCount = 1,
                    },
                },
                new
                {
                    date = yesterdayKey,
                    total = 18,
                    counts = new { completed = 17, failed = 1, cancelled = 0, pending = 0 },
                    durations = new
                    {
                        dispatchedCount = 18,
                        measuredCount = 18,
                        occupiedSeconds = 3240.0,
                        executionSeconds = 2700.0,
                        cleanupSeconds = 540.0,
                        editorActiveSeconds = 1860.0,
                        routerOverheadSeconds = 780.0,
                        nonEditorScriptSeconds = 600.0,
                        unmeasuredSeconds = 0.0,
                        zeroEditorScriptCount = 0,
                    },
                },
            ],
            ProjectCatalog = JsonSerializer.SerializeToElement(new object[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = @"D:\unity\projects\POB", mode = "direct", pending = 3, running = true, recorded = 597, legacyTasks = 0 },
                new { key = slot01Key, name = "POB_Verify_01", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_01", mode = "direct", pending = 0, running = false, recorded = 42, legacyTasks = 0 },
                new { key = slot02Key, name = "POB_Verify_02", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_02", mode = "direct", pending = 1, running = true, recorded = 38, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = JsonSerializer.SerializeToElement(new
            {
                available = true,
                daemonPid = 105116,
                counts = new { queued = 2, active = 1, blocked = 0, completed = 14, failed = 1 },
                branchLocks = new object[] { new { branch = "POB:/main", submissionId = "a1b2c3d4e5f67890" } },
                slots = new object[]
                {
                    new
                    {
                        slotId = "POB_Verify_01", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_01",
                        editorMode = "batchmode", state = "clean",
                        loadedChangeset = 20180, pendingCount = 0, editorPid = 9101,
                        editorModeActive = "batchmode", editorRamMb = 768.0, editorRunsSinceRestart = 3,
                        leaseSubmissionId = "", lastError = "",
                    },
                    new
                    {
                        slotId = "POB_Verify_02", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_02",
                        editorMode = "batchmode", state = "leased",
                        loadedChangeset = 20180, pendingCount = 3, editorPid = 9102,
                        editorModeActive = "batchmode", editorRamMb = 1433.6, editorRunsSinceRestart = 4,
                        leaseSubmissionId = "a1b2c3d4e5f67890",
                        leaseOwner = new { agent = "pro1", title = "战斗 HUD 布局修复" },
                        lastError = "",
                    },
                    new
                    {
                        slotId = "POB_Verify_03", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_03",
                        editorMode = "batchmode", state = "dirty_blocked",
                        loadedChangeset = 20179, pendingCount = 2, editorPid = 9103,
                        editorModeActive = "batchmode", editorRamMb = 1126.4, editorRunsSinceRestart = 2,
                        leaseSubmissionId = "", lastError = "检测到外部未归属修改，已暂停自动派单",
                        dirtySummary = new { pending = new[] { "Assets/Scripts/MobileViewportBottomTray.cs", "Assets/Scenes/BattleHud.unity" } },
                    },
                    new
                    {
                        slotId = "POB_Verify_04", projectPath = @"D:\unity\projects\_workspaces\POB_Verify_04",
                        editorMode = "on_demand_gui", state = "clean",
                        loadedChangeset = 20180, pendingCount = 0, editorPid = (int?)null,
                        editorModeActive = "", editorRamMb = (double?)null, editorRunsSinceRestart = 0,
                        leaseSubmissionId = "", lastError = "",
                    },
                },
                active = new object[]
                {
                    new
                    {
                        id = "a1b2c3d4e5f67890", displayName = "战斗 HUD 布局修复", phase = "verifying",
                        slotId = "POB_Verify_02", fileCount = 3,
                        startedAt = (double)(DateTimeOffset.UtcNow.ToUnixTimeSeconds() - 84),
                    },
                },
                queued = new object[]
                {
                    new { id = "b2c3d4e5f6789012", displayName = "背包排序规则校验", phase = "queued", slotId = "", fileCount = 4 },
                    new { id = "b2c3d4e5f6789013", displayName = "商店页签红点修复", phase = "queued", slotId = "", fileCount = 2 },
                },
                recent = new object[]
                {
                    new
                    {
                        id = "r1", displayName = "ZOS-1324 移动端底部栏适配", phase = "completed", outcome = "completed",
                        slotId = "POB_Verify_01", fileCount = 5, baseChangeset = 20179, landedChangeset = 20180,
                        startedAt = 1000.0, finishedAt = 1095.0,
                    },
                    new
                    {
                        id = "r2", displayName = "角色技能预编+EditMode 实测", phase = "completed", outcome = "completed",
                        slotId = "POB_Verify_02", fileCount = 2, baseChangeset = 20179, landedChangeset = (int?)null,
                        startedAt = 920.0, finishedAt = 968.0,
                    },
                    new
                    {
                        id = "r3", displayName = "音频混音器回归测试", phase = "failed_reclaimed", outcome = "failed",
                        slotId = "POB_Verify_03", fileCount = 3, baseChangeset = 20178, landedChangeset = (int?)null,
                        startedAt = 820.0, finishedAt = 842.0, error = "AudioMixerTests.FadeOut 断言失败",
                    },
                    new
                    {
                        id = "r4", displayName = "ZOS-1320 读档状态机收敛", phase = "completed", outcome = "completed",
                        slotId = "POB_Verify_01", fileCount = 4, baseChangeset = 20177, landedChangeset = 20178,
                        startedAt = 700.0, finishedAt = 775.0,
                    },
                    new
                    {
                        id = "r5", displayName = "主界面字体图集清理", phase = "completed", outcome = "completed",
                        slotId = "POB_Verify_02", fileCount = 6, baseChangeset = 20176, landedChangeset = 20177,
                        startedAt = 600.0, finishedAt = 664.0,
                    },
                },
            }),
        };
        handler.ProjectViews[slot02Key] = SecondActiveProject("1:24");
        AddSlotDetails(handler, Fixture.Project, 1_000, [0, 1_800_000], "snapshot-capture.py");
        AddSlotDetails(handler, slot01Key, 900_000, [0, 900_000]);
        AddSlotDetails(handler, slot02Key, 1_200_000, [0, 1_500_000], "verify-cleanup.py");

        const float scale = 1.5f;
        using (var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        {
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new(-30000, -30000),
        })
        {
            var area = new Rectangle(0, 0, (int)(1440 * scale), (int)(1000 * scale));
            form.ConfigureFor(new Rectangle(400, area.Bottom, 48, 44), true, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            form.Show();
            Pump(form.RefreshViewAsync());
            form.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            Save(form, Path.Combine(directory, "router-overview-144.png"));

            var board = AllControls(form).OfType<RouterVerifyBoard>().Single();
            board.ToggleSlot("POB_Verify_02");
            form.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            Save(form, Path.Combine(directory, "router-overview-expanded-144.png"));

            Pump(form.SelectTabAsync(RouterMonitorTab.QueueAndHistory));
            form.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            var detailsControls = AllControls(form).ToArray();
            var todayBtn = detailsControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 今日");
            var metricsStrip = detailsControls.OfType<RouterHistoryMetricsStrip>().Single();
            var historySummary = detailsControls.OfType<System.Windows.Forms.Label>().Single(l => l.AccessibleDescription?.Contains("记录快照") == true);
            var historyGrid = detailsControls.OfType<RouterGrid>().Single(g => g.Columns.Count == 6);
            Check(todayBtn.Selected
                && historySummary.Text == "36 条  ·  3 失败"
                && metricsStrip.Text.StartsWith("今日 36 条", StringComparison.Ordinal)
                && historyGrid.RowCount > 0
                && historyGrid.Rows.Cast<System.Windows.Forms.DataGridViewRow>()
                    .All(row => (row.Cells[0].Value?.ToString() ?? "").StartsWith(todayPrefix, StringComparison.Ordinal)),
                $"Queue & History capture aligns Today scope counts ({historySummary.Text} / {metricsStrip.Text}) and today-dated rows ({todayPrefix})");
            Save(form, Path.Combine(directory, "router-queue-history-144.png"));
            form.Close();
        }

        // P0 short-screen 144 DPI capture (1024x728 @ 1.5x with POB_Verify_02 expanded)
        using (var shortForm = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        {
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new(-30000, -30000),
        })
        {
            var shortArea = new Rectangle(0, 0, 1024, 728);
            shortForm.ConfigureFor(new Rectangle(400, shortArea.Bottom, 48, 44), true, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), shortArea);
            shortForm.Show();
            Pump(shortForm.RefreshViewAsync());
            var shortBoard = AllControls(shortForm).OfType<RouterVerifyBoard>().Single();
            var shortRecent = AllControls(shortForm).OfType<RouterRecentFeed>().Single();
            shortBoard.ToggleSlot("POB_Verify_02");
            shortForm.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            Check(shortRecent.Visible && shortRecent.Height >= 48,
                $"Short-screen overview capture keeps Recent Feed visible (height={shortRecent.Height})");
            Save(shortForm, Path.Combine(directory, "router-short-overview-144.png"));
            shortForm.Close();
        }

        // Short-screen 144 DPI capture with 4 primary projects (1024x728 @ 1.5x) proving zero clipping on Verify Board + Recent Feed.
        using (var fourProjHandler = CreateFourPrimaryProjectsVerifyFixture())
        using (var fourProjForm = new RouterMonitorForm(new RouterMonitorClient(fourProjHandler), observe: false)
        {
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new(-30000, -30000),
        })
        {
            var shortArea = new Rectangle(0, 0, 1024, 728);
            fourProjForm.ConfigureFor(new Rectangle(400, shortArea.Bottom, 48, 44), true, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), shortArea);
            fourProjForm.Show();
            Pump(fourProjForm.RefreshViewAsync());
            var shortBoard = AllControls(fourProjForm).OfType<RouterVerifyBoard>().Single();
            var shortRecent = AllControls(fourProjForm).OfType<RouterRecentFeed>().Single();

            // Verify POB_Verify_04 expanded fits cleanly first, then capture with POB_Verify_02 expanded so both drawer and trailing slots 03/04 are visible.
            shortBoard.ToggleSlot("POB_Verify_04");
            fourProjForm.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            using (var probe4 = new Bitmap(shortBoard.Width, shortBoard.Height))
                shortBoard.DrawToBitmap(probe4, shortBoard.ClientRectangle);
            Check(!shortBoard.GetExpandedActionBounds().IsEmpty
                && shortBoard.GetExpandedActionBounds().Bottom <= shortBoard.ClientSize.Height
                && shortBoard.GetExpandedDrawerBounds().Bottom <= shortBoard.ClientSize.Height,
                "Short-screen 4-project capture confirms POB_Verify_04 drawer & button stay unclipped");

            shortBoard.ToggleSlot("POB_Verify_02");
            fourProjForm.PerformLayout();
            System.Windows.Forms.Application.DoEvents();
            using (var rProbe = new Bitmap(shortRecent.Width, shortRecent.Height))
                shortRecent.DrawToBitmap(rProbe, shortRecent.ClientRectangle);
            using (var bProbe = new Bitmap(shortBoard.Width, shortBoard.Height))
                shortBoard.DrawToBitmap(bProbe, shortBoard.ClientRectangle);
            Check(shortRecent.Visible && shortRecent.Height >= 48 && shortRecent.VisibleRowCount >= 1
                && shortBoard.GetSlotRowBounds("POB_Verify_04").Bottom <= shortBoard.ClientSize.Height
                && shortBoard.GetExpandedDrawerBounds().Bottom <= shortBoard.ClientSize.Height
                && shortBoard.GetExpandedActionBounds().Bottom <= shortBoard.ClientSize.Height,
                $"Short-screen 4-project capture confirms zero clipping (recentH={shortRecent.Height}, recentRows={shortRecent.VisibleRowCount}, slot04Bottom={shortBoard.GetSlotRowBounds("POB_Verify_04").Bottom:0.##}, boardH={shortBoard.ClientSize.Height})");
            Save(fourProjForm, Path.Combine(directory, "router-short-4proj-144.png"));
            fourProjForm.Close();
        }
    }

    private static void CaptureHoverAndCloseUp(string directory)
    {
        foreach (var dpi in new[] { 96, 144, 192 })
        {
            using var form = new RouterMonitorForm(new RouterMonitorClient(new Fixture()), observe: false, initialProject: Fixture.Project);
            var scale = dpi / 96f;
            var area = new Rectangle(0, 0, (int)(1280 * scale), (int)(900 * scale));
            form.ConfigureFor(new Rectangle(400, area.Bottom, 48, 44), false, scale,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            form.Show(); form.RefreshViewAsync().GetAwaiter().GetResult();
            Check(!form.Pinned && form.Width == (int)(760 * scale), $"Hover uses the full monitor layout at {dpi} DPI");
        }
        // Close-up: the dock icon (26 px slot) for every state at 6x, with and without a queue.
        var states = new[] { "idle", "running", "waiting", "cleanup", "attention", "offline", "unknown" };
        const float zoom = 6;
        using var sheet = new Bitmap((int)(states.Length * 30 * zoom), (int)(64 * zoom));
        using var g = Graphics.FromImage(sheet);
        g.Clear(UiTokens.CardSurface);
        g.ScaleTransform(zoom, zoom);
        using var badge = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var caption = new Font("Segoe UI", 4.5f, FontStyle.Regular, GraphicsUnit.Pixel);
        for (var i = 0; i < states.Length; i++)
        {
            RouterCardRenderer.Draw(g, new RectangleF(i * 30 + 2, 2, 26, 26), Card(states[i]), badge, collapsed: true);
            RouterCardRenderer.Draw(g, new RectangleF(i * 30 + 2, 30, 26, 26), Card(states[i], i == 0 ? 1 : i * 7), badge, collapsed: true);
            g.DrawString(states[i], caption, Brushes.LightSlateGray, i * 30 + 3, 57);
        }
        sheet.Save(Path.Combine(directory, "router-icon-closeup.png"), ImageFormat.Png);
    }

    private static void CaptureIcons(string directory)
    {
        var states = new[] { "idle", "running", "cleanup", "waiting", "attention", "offline", "unknown" };
        const float scale = 1.5f;
        using var bitmap = new Bitmap((int)(states.Length * 76 * scale), (int)(76 * scale));
        using var graphics = Graphics.FromImage(bitmap);
        graphics.Clear(Color.FromArgb(17, 21, 29));
        graphics.ScaleTransform(scale, scale);
        using var font = new Font("Cascadia Mono", 8.5f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var cardFill = new SolidBrush(Color.FromArgb(30, 41, 59));
        for (var i = 0; i < states.Length; i++)
        {
            var bounds = new RectangleF(i * 76 + 4, 4, 48, 36);
            graphics.FillRoundedRectangle(cardFill, bounds, 7);
            RouterCardRenderer.Draw(graphics, bounds, Card(states[i], new[] { 0, 1, 9, 10, 11, 99, 100 }[i]), font);
            graphics.DrawString(states[i], font, Brushes.LightSlateGray, i * 76 + 4, 48);
        }
        bitmap.Save(Path.Combine(directory, "router-bar-icons-144.png"), ImageFormat.Png);
    }

    internal static void CaptureMonitor(string directory)
    {
        Directory.CreateDirectory(directory);
        using var handler = new Fixture { QueuePriorities = true };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        {
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new(-30000, -30000),
        };
        form.Prewarm(1.5f, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette));
        form.SetPinned(true);
        form.Show();
        Pump(form.RefreshViewAsync());
        Pump(form.HistoryAsync(forceRefresh: true));
        var path = Path.Combine(directory, "panel-router-current.png");
        Save(form, path);
        Console.WriteLine(path + " " + form.ClientSize.Width + "x" + form.ClientSize.Height);
        form.Close();
    }

    private static void Save(System.Windows.Forms.Form form, string path)
    {
        using var bitmap = new Bitmap(form.ClientSize.Width, form.ClientSize.Height);
        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        bitmap.Save(path, ImageFormat.Png);
    }

    private static void SaveRecordDialog(System.Windows.Forms.Form form, string path)
    {
        System.Windows.Forms.Application.DoEvents();
        using var bitmap = new Bitmap(form.ClientSize.Width, form.ClientSize.Height);
        using var graphics = Graphics.FromImage(bitmap);
        var hdc = graphics.GetHdc();
        try { Check(PrintWindow(form.Handle, hdc, 1), "Record detail renders its native client"); }
        finally { graphics.ReleaseHdc(hdc); }
        bitmap.Save(path, ImageFormat.Png);
    }

    [DllImport("user32.dll")]
    private static extern bool PrintWindow(nint window, nint hdc, uint flags);
}
