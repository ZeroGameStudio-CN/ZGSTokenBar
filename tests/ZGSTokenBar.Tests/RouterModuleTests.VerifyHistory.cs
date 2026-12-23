using System.Drawing;
using System.Globalization;
using System.Text.Json;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

internal static partial class RouterModuleTests
{
    private static void VerifyHistoryChecks()
    {
        var now = DateTimeOffset.UtcNow;
        var nowUnix = now.ToUnixTimeSeconds();
        var todayLocal = DateOnly.FromDateTime(DateTime.Now);
        var todayKey = todayLocal.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        var yesterdayLocal = todayLocal.AddDays(-1);
        var yesterdayKey = yesterdayLocal.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        var yesterdayUnix = new DateTimeOffset(yesterdayLocal.ToDateTime(new TimeOnly(15, 30)), TimeZoneInfo.Local.GetUtcOffset(DateTime.Now)).ToUnixTimeSeconds();
        var todayBaseUnix = new DateTimeOffset(todayLocal.ToDateTime(new TimeOnly(10, 0)), TimeZoneInfo.Local.GetUtcOffset(DateTime.Now)).ToUnixTimeSeconds();

        var headlessKey = new string('1', 64);
        var guiKey = new string('2', 64);
        var p5Key = new string('e', 64);
        const string pobPath = @"D:\unity\projects\POB";
        const string headlessPath = @"D:\unity\projects\_workspaces\POB_Headless";
        const string guiPath = @"D:\unity\projects\_workspaces\POB_GUI";
        const string p5Path = @"D:\unity\projects\ZGSProject_5";

        JsonElement BuildOverview(long updatedAt, int completed, int failed, int cancelled, int running, object[] recent, object[]? queued = null, bool includeOffline = false)
        {
            var slotList = new List<object>
            {
                new { slotId = "POB_Headless", displayLabel = "POB 无头", projectPath = headlessPath, editorMode = "batchmode", editorModeActive = "batchmode", state = running > 0 ? "leased" : "clean", repoBranchKey = "POB:/main", loadedChangeset = 20679 },
                new { slotId = "POB_GUI", displayLabel = "POB GUI", projectPath = guiPath, editorMode = "on_demand_gui", editorModeActive = "", state = "clean", repoBranchKey = "POB:/main", loadedChangeset = 20679 },
            };
            if (includeOffline)
            {
                slotList.Add(new { slotId = "POB_Cold_01", displayLabel = "POB 冷备", projectPath = @"D:\unity\projects\_workspaces\POB_Cold_01", editorMode = "batchmode", editorModeActive = "", state = "offline", repoBranchKey = "POB:/main", loadedChangeset = 20679 });
            }
            return JsonSerializer.SerializeToElement(new
            {
                available = true,
                updatedAt,
                daemonPid = 4242,
                counts = new { queued = queued?.Length ?? 0, running, blockedSlots = 0, completed, failed, cancelled },
                slots = slotList,
                active = Array.Empty<object>(),
                queued = queued ?? Array.Empty<object>(),
                recent,
            });
        }

        object[] initialRecent =
        [
            new
            {
                id = "a0000000000000000000000000000001",
                displayName = "verify:enemy-vfx",
                phase = "completed",
                outcome = "completed",
                slotId = "POB_Headless",
                verifyKind = "test",
                verifyOnly = true,
                capability = "headless",
                repoBranchKey = "POB:/main",
                primaryProjectPath = "D:/unity/projects/POB",
                fileCount = 7,
                baseChangeset = 20679,
                landedChangeset = (int?)null,
                createdAt = (double)(todayBaseUnix + 300),
                startedAt = (double)(todayBaseUnix + 340),
                finishedAt = (double)(todayBaseUnix + 460),
                updatedAt = (double)(todayBaseUnix + 460),
                owner = new { agent = "codex", title = "VFX 回归" },
            },
            new
            {
                id = "a0000000000000000000000000000002",
                displayName = "verify:boss-coop",
                phase = "failed_reclaimed",
                outcome = "failed",
                slotId = "POB_GUI",
                verifyKind = "stages",
                verifyOnly = true,
                capability = "gui",
                repoBranchKey = "POB:/main",
                primaryProjectPath = "D:/unity/projects/POB",
                fileCount = 3,
                baseChangeset = 20679,
                landedChangeset = (int?)null,
                reasonCode = "verification_failed",
                errorCode = "verification_failed",
                error = "PlayMode smoke check failed",
                createdAt = (double)(todayBaseUnix + 100),
                startedAt = (double)(todayBaseUnix + 120),
                finishedAt = (double)(todayBaseUnix + 210),
                updatedAt = (double)(todayBaseUnix + 210),
            },
            new
            {
                id = "a0000000000000000000000000000003",
                displayName = "submit:hud-fix",
                phase = "completed",
                outcome = "completed",
                slotId = "POB_Headless",
                verifyKind = "compile",
                verifyOnly = false,
                capability = "headless",
                repoBranchKey = "POB:/main",
                primaryProjectPath = "D:/unity/projects/POB",
                fileCount = 2,
                baseChangeset = 20670,
                landedChangeset = 20671,
                createdAt = (double)yesterdayUnix,
                startedAt = (double)(yesterdayUnix + 15),
                finishedAt = (double)(yesterdayUnix + 95),
                updatedAt = (double)(yesterdayUnix + 95),
            },
            new
            {
                id = "a0000000000000000000000000000004",
                displayName = "verify:stale-branch",
                phase = "failed_reclaimed",
                outcome = "failed",
                slotId = "",
                verifyKind = "compile",
                verifyOnly = true,
                capability = "headless",
                repoBranchKey = "POB:/main",
                primaryProjectPath = "D:/unity/projects/POB",
                reasonCode = "candidate_base_drift",
                error = "Base changeset drifted",
                createdAt = (double)(todayBaseUnix + 50),
                startedAt = (double?)null,
                finishedAt = (double)(todayBaseUnix + 55),
                updatedAt = (double)(todayBaseUnix + 55),
            },
        ];

        using var handler = new Fixture
        {
            Empty = true,
            EmptyQueue = true,
            RespectDayFilter = true,
            HistoryDays = [],
            HistoryItems = [],
            AdvertiseVerifyOverview = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
                new { key = headlessKey, name = "POB_Headless", projectPath = headlessPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
                new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
                new { key = p5Key, name = "ZGSProject_5", projectPath = p5Path, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = BuildOverview(nowUnix, completed: 2, failed: 2, cancelled: 0, running: 2, recent: initialRecent,
                queued:
                [
                    new { id = "q0000000000000000000000000000001", displayName = "无头回归", capability = "headless", phase = "queued", slotId = "", repoBranchKey = "POB:/main", priority = "normal", createdAt = nowUnix - 20, queueOrder = 1 },
                ],
                includeOffline: true),
        };

        // 1. RouterPlugin promotes active Verify Router slots on idle Direct Core and excludes offline standby slots.
        using (var plugin = new RouterPlugin(new RouterMonitorClient(handler)))
        {
            var reading = plugin.RefreshAsync(default).AsTask().GetAwaiter().GetResult();
            var summary = reading.Card!.Summary.ToDictionary(item => item.LabelKey);
            Check(reading.Connected
                && summary["router.state"].Status == "running"
                && summary["router.phase"].Value.Text == "验证中"
                && summary["router.state"].Value.Text!.StartsWith("验证中 (2)", StringComparison.Ordinal)
                && summary["router.verify.slots"].Value.Text == "0/1 就绪 · 1 验证",
                "Active Verify pool promotes taskbar state to running and excludes offline slots from hotTotal");
        }

        using var client = new RouterMonitorClient(handler);
        var all = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();

        // 2. on_demand_gui slot accepts headless queued tasks too.
        var guiQueue = client.WaitingPageAsync(all with { ProjectKey = guiKey }, 0, default, 10).GetAwaiter().GetResult();
        Check(RouterJson.Integer(guiQueue, "total") == 1,
            "on_demand_gui slot matches headless queued submissions");

        // 3. AllProjects, Primary (POB), Slot (POB_Headless / POB_GUI), and unrelated (P5) history scopes + filters.
        var todayAll = client.HistoryPageAsync(all, "all", "finished", todayKey, "", 0, limit: 20).GetAwaiter().GetResult();
        var todayItems = RouterJson.Rows(todayAll, "items").ToArray();
        Check(RouterJson.Integer(todayAll, "total") == 3 && todayItems.Length == 3
            && todayItems.All(VerifyHistory.IsPoolRow)
            && RouterJson.Text(todayItems[0], "task") == "POB 无头 · verify:enemy-vfx"
            && RouterJson.Number(todayItems[0], "occupiedSeconds") == 120
            && RouterJson.Number(todayItems[0], "queueSeconds") == 40
            && RouterJson.Text(todayItems[1], "failureClass") == "verification_failed"
            && RouterJson.Text(todayItems[2], "failureClass") == "candidate_base_drift"
            && RouterJson.Integer(RouterJson.Field(todayAll, "counts"), "completed") == 1
            && RouterJson.Integer(RouterJson.Field(todayAll, "counts"), "failed") == 2
            && RouterJson.Rows(todayAll, "days").Count() == 2,
            "AllProjects Today history surfaces Verify Router v5 runs, counts, timings, failure classes, and multi-day buckets");

        var primaryAll = client.HistoryPageAsync(all with { ProjectKey = Fixture.Project }, "all", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        var headlessOnly = client.HistoryPageAsync(all with { ProjectKey = headlessKey }, "all", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        var guiOnly = client.HistoryPageAsync(all with { ProjectKey = guiKey }, "all", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        var p5Only = client.HistoryPageAsync(all with { ProjectKey = p5Key }, "all", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        Check(RouterJson.Integer(primaryAll, "total") == 4
            && RouterJson.Integer(headlessOnly, "total") == 2
            && RouterJson.Text(RouterJson.Rows(headlessOnly, "items").First(), "task") == "verify:enemy-vfx"
            && RouterJson.Integer(guiOnly, "total") == 1
            && RouterJson.Text(RouterJson.Rows(guiOnly, "items").Single(), "task") == "verify:boss-coop"
            && RouterJson.Integer(p5Only, "total") == 0,
            "Primary project matches Verify history by normalized primaryProjectPath, slots filter to their own runs, and unrelated projects stay isolated");

        var onlyCompile = client.HistoryPageAsync(all, "compile", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        var onlyPlayMode = client.HistoryPageAsync(all, "playmode", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        var onlyFailed = client.HistoryPageAsync(all, "all", "failed", todayKey, "", 0, limit: 20).GetAwaiter().GetResult();
        var onlyQuery = client.HistoryPageAsync(all, "all", "finished", "all", "cs:20671", 0, limit: 20).GetAwaiter().GetResult();
        var noCli = client.HistoryPageAsync(all, "script_no_cli", "finished", "all", "", 0, limit: 20).GetAwaiter().GetResult();
        Check(RouterJson.Integer(onlyCompile, "total") == 2
            && RouterJson.Integer(onlyPlayMode, "total") == 1
            && RouterJson.Integer(onlyFailed, "total") == 2
            && RouterJson.Integer(onlyQuery, "total") == 1
            && RouterJson.Integer(noCli, "total") == 0,
            "Kind, outcome, query, and script_no_cli filters apply accurately to Verify Router history");

        // 4. Interleaved Direct Core + Verify History pagination preserves global order across page boundaries.
        handler.HistoryItems =
        [
            JsonSerializer.SerializeToElement(new { id = "d001", task = "Direct Newest", outcome = "completed", createdAt = (double)(todayBaseUnix + 500) }),
            JsonSerializer.SerializeToElement(new { id = "d002", task = "Direct Middle", outcome = "completed", createdAt = (double)(todayBaseUnix + 200) }),
            JsonSerializer.SerializeToElement(new { id = "d003", task = "Direct Older", outcome = "completed", createdAt = (double)(todayBaseUnix + 10) }),
        ];
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new[]
        {
            new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 3, legacyTasks = 0 },
            new { key = headlessKey, name = "POB_Headless", projectPath = headlessPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
        });
        var mixedSnap = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        var page1 = client.HistoryPageAsync(mixedSnap, "all", "finished", todayKey, "", 0, limit: 2).GetAwaiter().GetResult();
        var page2 = client.HistoryPageAsync(mixedSnap, "all", "finished", todayKey, "", 2, limit: 2).GetAwaiter().GetResult();
        var page3 = client.HistoryPageAsync(mixedSnap, "all", "finished", todayKey, "", 4, limit: 2).GetAwaiter().GetResult();
        var pagedIds = RouterJson.Rows(page1, "items").Concat(RouterJson.Rows(page2, "items")).Concat(RouterJson.Rows(page3, "items"))
            .Select(r => RouterJson.Text(r, "id")).ToArray();
        Check(RouterJson.Integer(page1, "total") == 6 && pagedIds.Length == 6
            && pagedIds.SequenceEqual(new[]
            {
                "d001",
                "verify:a0000000000000000000000000000001",
                "d002",
                "verify:a0000000000000000000000000000002",
                "verify:a0000000000000000000000000000004",
                "d003",
            }),
            "Interleaved Direct Core and Verify Router history pages stay strictly time-ordered across page boundaries");

        // 5. Record dialog surfaces Verify metadata without fabricating Direct Core slot breakdown.
        using (var failDialog = RouterMonitorForm.CreateRecordDialog(todayItems[1]))
        {
            var dialogText = string.Join(Environment.NewLine, AllControls(failDialog).Select(c => c.Text));
            Check(dialogText.Contains("验证失败")
                && dialogText.Contains("POB GUI (POB_GUI)")
                && dialogText.Contains("PlayMode smoke check failed")
                && dialogText.Contains("验证执行")
                && !dialogText.Contains("槽位时间拆解"),
                "Verify history record dialog renders slot, error, and clean stage timings");
        }

        // 6. RouterMonitorForm renders Verify history on empty Direct Core and auto-refreshes when a new v5 run finishes.
        handler.HistoryItems = [];
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new[]
        {
            new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            new { key = headlessKey, name = "POB_Headless", projectPath = headlessPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            new { key = guiKey, name = "POB_GUI", projectPath = guiPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
        });
        handler.VerifyOverviewPayload = BuildOverview(nowUnix - 10, completed: 2, failed: 2, cancelled: 0, running: 0, recent: initialRecent);
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = FormStartPosition.Manual, Location = new(-30000, -30000) };
        var area = new Rectangle(-30000, -30000, 1920, 1080);
        form.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        form.Show();
        Pump(form.SetDetailsAsync(true));
        Pump(form.RefreshViewAsync());
        var historyGrid = AllControls(form).OfType<RouterGrid>().Single(g => g.ColumnCount == 6);
        var strip = AllControls(form).OfType<RouterHistoryMetricsStrip>().Single();
        Check(form.RecentCount == 3 && historyGrid.RowCount == 3
            && historyGrid.Rows[1].Cells[3].Value?.ToString() == "验证失败"
            && historyGrid.Rows[2].Cells[3].Value?.ToString() == "基线漂移"
            && strip.Text == "今日 3 条",
            "RouterMonitorForm displays Verify Router v5 Today history and failure badges when Direct Core has zero runs");

        // Unchanged terminal counts with a newer root updatedAt must keep VerifyHistory.Signature stable.
        var sig1 = VerifyHistory.Signature(handler.VerifyOverviewPayload, now);
        var polledUnchanged = BuildOverview(nowUnix - 5, completed: 2, failed: 2, cancelled: 0, running: 1, recent: initialRecent);
        var sig2 = VerifyHistory.Signature(polledUnchanged, now);
        Check(sig1 == sig2, "Verify history signature ignores root updatedAt and running-only polls");

        // New finished Verify run changes signature and updates the grid cleanly on refresh.
        object[] updatedRecent =
        [
            new
            {
                id = "a0000000000000000000000000000009",
                displayName = "verify:brand-new",
                phase = "completed",
                outcome = "completed",
                slotId = "POB_Headless",
                verifyKind = "test",
                verifyOnly = true,
                capability = "headless",
                repoBranchKey = "POB:/main",
                primaryProjectPath = "D:/unity/projects/POB",
                createdAt = (double)(todayBaseUnix + 600),
                startedAt = (double)(todayBaseUnix + 605),
                finishedAt = (double)(todayBaseUnix + 665),
                updatedAt = (double)(todayBaseUnix + 665),
            },
            .. initialRecent,
        ];
        handler.VerifyOverviewPayload = BuildOverview(nowUnix, completed: 3, failed: 2, cancelled: 0, running: 0, recent: updatedRecent);
        var sig3 = VerifyHistory.Signature(handler.VerifyOverviewPayload, now);
        Check(sig3 != sig1, "Verify history signature changes when a new Verify submission finishes");
        Pump(form.RefreshViewAsync(forceHistory: true));
        Check(form.RecentCount == 4
            && RouterJson.Text((JsonElement)historyGrid.Rows[0].Tag!, "id") == "verify:a0000000000000000000000000000009",
            "New finished Verify Router submission immediately appears at top of History grid");
        form.Close();

        // 7. Full server-backed /api/verify/history supports >30 items/day, multi-day totals, and seamless paging into Direct Core.
        var todayTotal = 45;
        var yesterdayTotal = 35;
        var allServerVerify = new List<JsonElement>(todayTotal + yesterdayTotal);
        for (var i = 0; i < todayTotal; i++)
        {
            var ts = todayBaseUnix + 10_000 - i * 10;
            var dt = DateTimeOffset.FromUnixTimeSeconds(ts).ToLocalTime();
            allServerVerify.Add(JsonSerializer.SerializeToElement(new
            {
                historyKind = "verify",
                id = $"verify:t{i:000}",
                task = $"POB 无头01 · today-run-{i}",
                displayName = $"today-run-{i}",
                slotId = "POB_Headless",
                slotLabel = "POB 无头01",
                outcome = i % 5 == 0 ? "failed" : "completed",
                cleanupVerified = true,
                createdAt = (double)ts,
                createdLocal = dt.ToString("O", CultureInfo.InvariantCulture),
                executionSeconds = 60.0,
                occupiedSeconds = 60.0,
                dayKey = todayKey,
            }));
        }
        for (var i = 0; i < yesterdayTotal; i++)
        {
            var ts = yesterdayUnix - i * 10;
            var dt = DateTimeOffset.FromUnixTimeSeconds(ts).ToLocalTime();
            allServerVerify.Add(JsonSerializer.SerializeToElement(new
            {
                historyKind = "verify",
                id = $"verify:y{i:000}",
                task = $"POB 无头01 · yday-run-{i}",
                displayName = $"yday-run-{i}",
                slotId = "POB_Headless",
                slotLabel = "POB 无头01",
                outcome = "completed",
                cleanupVerified = true,
                createdAt = (double)ts,
                createdLocal = dt.ToString("O", CultureInfo.InvariantCulture),
                executionSeconds = 45.0,
                occupiedSeconds = 45.0,
                dayKey = yesterdayKey,
            }));
        }
        var twoDaysAgo = todayLocal.AddDays(-2);
        var twoDaysAgoKey = twoDaysAgo.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        var twoDaysAgoUnix = new DateTimeOffset(twoDaysAgo.ToDateTime(new TimeOnly(12, 0)), TimeZoneInfo.Local.GetUtcOffset(DateTime.Now)).ToUnixTimeSeconds();
        using var serverHandler = new Fixture
        {
            Empty = true,
            EmptyQueue = true,
            RespectDayFilter = true,
            AdvertiseVerifyOverview = true,
            AdvertiseVerifyHistory = true,
            VerifyOverviewPayload = BuildOverview(nowUnix, completed: 71, failed: 9, cancelled: 0, running: 0, recent: initialRecent),
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 10, legacyTasks = 0 },
            }),
            HistoryItems = Enumerable.Range(0, 10).Select(i => JsonSerializer.SerializeToElement(new
            {
                id = $"direct-{i:00}",
                task = $"Direct Legacy {i}",
                outcome = "completed",
                createdAt = (double)(twoDaysAgoUnix - i * 60),
            })).ToArray(),
            VerifyHistoryResponder = queryStr =>
            {
                var q = System.Web.HttpUtility.ParseQueryString(queryStr);
                var dayArg = q["day"] ?? "all";
                var off = int.Parse(q["offset"] ?? "0", CultureInfo.InvariantCulture);
                var lim = int.Parse(q["limit"] ?? "50", CultureInfo.InvariantCulture);
                var matched = dayArg == "all" ? allServerVerify : allServerVerify.Where(e => RouterJson.Text(e, "dayKey") == dayArg).ToList();
                var days = new object[]
                {
                    new
                    {
                        date = todayKey,
                        total = todayTotal,
                        counts = new { completed = 36, failed = 9, cancelled = 0, pending = 0 },
                        durations = new
                        {
                            dispatchedCount = todayTotal,
                            measuredCount = todayTotal,
                            occupiedSeconds = todayTotal * 60.0,
                            executionSeconds = todayTotal * 60.0,
                            cleanupSeconds = 0.0,
                            editorActiveSeconds = todayTotal * 45.0,
                            routerOverheadSeconds = todayTotal * 15.0,
                            nonEditorScriptSeconds = 0.0,
                            unmeasuredSeconds = 0.0,
                            zeroEditorScriptCount = 0,
                        },
                    },
                    new
                    {
                        date = yesterdayKey,
                        total = yesterdayTotal,
                        counts = new { completed = yesterdayTotal, failed = 0, cancelled = 0, pending = 0 },
                        durations = new
                        {
                            dispatchedCount = yesterdayTotal,
                            measuredCount = 0,
                            occupiedSeconds = yesterdayTotal * 45.0,
                            executionSeconds = yesterdayTotal * 45.0,
                            cleanupSeconds = 0.0,
                            editorActiveSeconds = 0.0,
                            routerOverheadSeconds = 0.0,
                            nonEditorScriptSeconds = 0.0,
                            unmeasuredSeconds = yesterdayTotal * 45.0,
                            zeroEditorScriptCount = 0,
                        },
                    },
                };
                return JsonSerializer.SerializeToElement(new
                {
                    available = true,
                    total = matched.Count,
                    offset = off,
                    limit = lim,
                    items = matched.Skip(off).Take(lim).ToArray(),
                    counts = new
                    {
                        completed = matched.Count(e => RouterJson.Text(e, "outcome") == "completed"),
                        failed = matched.Count(e => RouterJson.Text(e, "outcome") == "failed"),
                        cancelled = 0,
                    },
                    days,
                    groups = Array.Empty<object>(),
                });
            },
        };
        using var serverClient = new RouterMonitorClient(serverHandler);
        var serverAll = serverClient.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Check(serverAll.SupportsVerifyHistory, "Snapshot detects verify-history capability");

        // Today returns all 45 runs (not capped at 30) and pages cleanly to offset=40
        var srvToday0 = serverClient.HistoryPageAsync(serverAll, "all", "finished", todayKey, "", 0, limit: 20).GetAwaiter().GetResult();
        var srvToday40 = serverClient.HistoryPageAsync(serverAll, "all", "finished", todayKey, "", 40, limit: 20).GetAwaiter().GetResult();
        Check(RouterJson.Integer(srvToday0, "total") == 55 // 45 verify + 10 fixture direct rows (Fixture.HistoryItems ignores day)
            && RouterJson.Rows(srvToday0, "items").Count() == 20
            && RouterJson.Text(RouterJson.Rows(srvToday0, "items").First(), "id") == "verify:t000"
            && RouterJson.Rows(srvToday40, "items").Count() == 15
            && RouterJson.Text(RouterJson.Rows(srvToday40, "items").First(), "id") == "verify:t040"
            && RouterJson.Text(RouterJson.Rows(srvToday40, "items").ElementAt(5), "id") == "direct-00"
            && RouterJson.Rows(srvToday0, "days").Any(d => RouterJson.Text(d, "date") == todayKey && RouterJson.Integer(d, "total") == 45)
            && RouterJson.Rows(srvToday0, "days").Any(d => RouterJson.Text(d, "date") == yesterdayKey && RouterJson.Integer(d, "total") == 35),
            "Server-backed /api/verify/history returns full >30 daily totals, multi-day breakdown, and seamless Verify->Direct boundary paging");

        // All dates combines 80 Verify + 10 Direct = 90 and straddles boundary cleanly at offset=75
        var srvBoundary = serverClient.HistoryPageAsync(serverAll, "all", "finished", "all", "", 75, limit: 10).GetAwaiter().GetResult();
        var boundaryIds = RouterJson.Rows(srvBoundary, "items").Select(e => RouterJson.Text(e, "id")).ToArray();
        Check(RouterJson.Integer(srvBoundary, "total") == 90 && boundaryIds.Length == 10
            && boundaryIds[0] == "verify:y030" && boundaryIds[4] == "verify:y034" && boundaryIds[5] == "direct-00" && boundaryIds[9] == "direct-04",
            "All-dates pagination seamlessly straddles Verify->Direct boundary at offset=75 without skips or duplicates");

        // 8. Merged per-day Verify durations power daily throughput + compact overview exposes 今日/全部日期 directly.
        var mergedTodaySummary = RouterTaskPresentation.SummarizeDailyThroughput(RouterJson.Rows(srvToday0, "days"), todayLocal, todayKey);
        Check(mergedTodaySummary.HasDurations
            && Math.Abs(mergedTodaySummary.TodayOccupiedSeconds - todayTotal * 60.0) < 0.01
            && mergedTodaySummary.TodayTotal == todayTotal,
            "Verify per-day durations flow through MergeServerPages into Today throughput metrics");

        using var compactForm = new RouterMonitorForm(new RouterMonitorClient(serverHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = FormStartPosition.Manual, Location = new(-30000, -30000) };
        compactForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        compactForm.Show();
        Pump(compactForm.RefreshViewAsync());
        var compactControls = AllControls(compactForm).ToArray();
        var compactToday = compactControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 今日");
        var compactAll = compactControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 全部");
        var compactStrip = compactControls.OfType<RouterHistoryMetricsStrip>().Single();
        Check(!compactForm.DetailsVisible
            && compactToday.Visible && compactAll.Visible && compactToday.Selected && !compactAll.Selected
            && compactStrip.Visible && compactStrip.TimingSummary.Contains("总占用"),
            "Compact overview keeps 今日/全部日期 visible and displays Verify daily duration breakdown on 今日");
        compactAll.PerformClick();
        Pump(Task.Delay(80));
        Check(!compactForm.DetailsVisible && compactForm.HistoryScope == RouterHistoryRangeKind.All
            && compactAll.Selected && !compactToday.Selected,
            "Clicking 全部日期 directly in compact overview switches scope without requiring 明细");
        compactForm.Close();

        // 9. Single authoritative source: when SupportsVerifyHistory == true, /api/verify/history failure/timeout/warming
        //    MUST NOT fall back to 30-item overview.recent, and UI preserves last committed rows.
        foreach (var failureMode in new[] { "503", "timeout", "warming", "unavailable" })
        {
            serverHandler.VerifyHistoryFailureMode = failureMode;
            Throws<Exception>(() => serverClient.HistoryPageAsync(serverAll, "all", "finished", todayKey, "", 0, limit: 20).GetAwaiter().GetResult());
        }
        serverHandler.VerifyHistoryFailureMode = "none";

        using var authForm = new RouterMonitorForm(new RouterMonitorClient(serverHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = FormStartPosition.Manual, Location = new(-30000, -30000) };
        authForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        authForm.Show();
        Pump(authForm.SetDetailsAsync(true));
        Pump(authForm.RefreshViewAsync());
        var authGrid = AllControls(authForm).OfType<RouterGrid>().Single(g => g.ColumnCount == 6);
        var authSummary = AllControls(authForm).OfType<Label>().Single(l => l.AccessibleDescription?.Contains("记录快照") == true);
        var initialTopId = RouterJson.Text((JsonElement)authGrid.Rows[0].Tag!, "id");
        Check(initialTopId == "verify:t000" && authSummary.Text.StartsWith("55 条", StringComparison.Ordinal),
            "Server-backed Verify history loads full 55 rows before injecting outage");

        serverHandler.VerifyHistoryFailureMode = "503";
        Pump(authForm.RefreshViewAsync(forceHistory: true));
        Check(authGrid.RowCount > 0
            && RouterJson.Text((JsonElement)authGrid.Rows[0].Tag!, "id") == initialTopId
            && authSummary.Text.Contains("暂不可用") && authSummary.Text.Contains("上次记录"),
            "Verify history 503 preserves last committed server rows and never falls back to 30-item overview.recent");

        serverHandler.VerifyHistoryFailureMode = "timeout";
        Pump(authForm.RefreshViewAsync(forceHistory: true));
        Check(authGrid.RowCount > 0
            && RouterJson.Text((JsonElement)authGrid.Rows[0].Tag!, "id") == initialTopId
            && authSummary.Text.Contains("超时") && authSummary.Text.Contains("上次记录"),
            "Verify history timeout preserves last committed server rows and displays timeout indicator");
        serverHandler.VerifyHistoryFailureMode = "none";
        authForm.Close();

        // 10. OverviewHistoryPageAsync partial-success protection: if allVerify succeeds but primaryVerify fails,
        //     ProjectHistory must be null so Direct-only rows never pollute the primary project cache.
        var previousResponder = serverHandler.VerifyHistoryResponder;
        serverHandler.VerifyHistoryRawResponder = queryStr =>
        {
            var q = System.Web.HttpUtility.ParseQueryString(queryStr);
            if (!string.Equals(q["scope"], "all", StringComparison.Ordinal))
                return new System.Net.Http.HttpResponseMessage(System.Net.HttpStatusCode.ServiceUnavailable)
                { Content = new System.Net.Http.StringContent("{\"error\":\"Primary scope failed\"}", System.Text.Encoding.UTF8, "application/json") };
            return new System.Net.Http.HttpResponseMessage(System.Net.HttpStatusCode.OK)
            { Content = new System.Net.Http.StringContent(JsonSerializer.Serialize(previousResponder!(queryStr)), System.Text.Encoding.UTF8, "application/json") };
        };
        var (overviewPagePartial, primaryHistoryPartial) = serverClient.OverviewHistoryPageAsync(
            serverAll, Fixture.Project, "all", "finished", todayKey, "", 20).GetAwaiter().GetResult();
        Check(RouterJson.Integer(overviewPagePartial, "total") == 55 && primaryHistoryPartial is null,
            "OverviewHistoryPageAsync returns null ProjectHistory when primary Verify history fails, preventing Direct-only cache pollution");
        serverHandler.VerifyHistoryRawResponder = null;

        // 11. VerifyHistory.Signature prefers historyRevision (long or string) and stays stable even if overview crosses 120s staleness.
        var staleWithRevLong = JsonSerializer.SerializeToElement(new { available = true, updatedAt = nowUnix - 300, historyRevision = 42L, slots = Array.Empty<object>(), counts = new { completed = 1 } });
        var freshWithSameRevLong = JsonSerializer.SerializeToElement(new { available = true, updatedAt = nowUnix, historyRevision = 42L, slots = Array.Empty<object>(), counts = new { completed = 99 } });
        var withNextRevString = JsonSerializer.SerializeToElement(new { available = true, updatedAt = nowUnix, historyRevision = "rev-43", slots = Array.Empty<object>(), counts = new { completed = 99 } });
        Check(VerifyHistory.Signature(staleWithRevLong, now) == "rev:42"
            && VerifyHistory.Signature(freshWithSameRevLong, now) == "rev:42"
            && VerifyHistory.Signature(withNextRevString, now) == "rev:rev-43",
            "VerifyHistory.Signature prioritizes historyRevision and does not collapse to empty string when overview turns stale");

        // 12. RouterMonitorClient treats api/verify/history as a history route (12s timeout + 2 MiB response limit).
        Check(RouterMonitorClient.IsHistoryRoute("api/history")
            && RouterMonitorClient.IsHistoryRoute("api/history?project=abc")
            && RouterMonitorClient.IsHistoryRoute("api/verify/history")
            && RouterMonitorClient.IsHistoryRoute("api/verify/history?scope=all")
            && !RouterMonitorClient.IsHistoryRoute("api/verify/overview")
            && RouterMonitorClient.RouteTimeout("api/verify/history?scope=all") == TimeSpan.FromSeconds(12)
            && RouterMonitorClient.RouteMaxBytes("api/verify/history?scope=all") == 2 * 1024 * 1024,
            "RouterMonitorClient classifies api/verify/history as a history route with 12s timeout and 2 MiB limit");

        var payload15MiB = "{\"available\":true,\"total\":0,\"offset\":0,\"limit\":20,\"items\":[],\"padding\":\"" + new string('a', 1536 * 1024) + "\"}";
        serverHandler.VerifyHistoryRawResponder = _ => new System.Net.Http.HttpResponseMessage(System.Net.HttpStatusCode.OK)
        { Content = new System.Net.Http.StringContent(payload15MiB, System.Text.Encoding.UTF8, "application/json") };
        var largeVerifyHistory = serverClient.ReadAsync("api/verify/history?scope=all").GetAwaiter().GetResult();
        Check(RouterJson.Boolean(largeVerifyHistory, "available"),
            "api/verify/history accepts payloads between 1 MiB and 2 MiB");

        var payloadOver2MiB = "{\"available\":true,\"padding\":\"" + new string('a', 2 * 1024 * 1024 + 64) + "\"}";
        serverHandler.VerifyHistoryRawResponder = _ => new System.Net.Http.HttpResponseMessage(System.Net.HttpStatusCode.OK)
        { Content = new System.Net.Http.StringContent(payloadOver2MiB, System.Text.Encoding.UTF8, "application/json") };
        Throws<InvalidDataException>(() => serverClient.ReadAsync("api/verify/history?scope=all").GetAwaiter().GetResult());
        serverHandler.VerifyHistoryRawResponder = null;

        // 13. Pagination chunk revision consistency check rejects mid-pagination revision drift.
        var driftCalls = 0;
        var interleavedHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            AdvertiseVerifyHistory = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 5, legacyTasks = 0 },
            }),
            HistoryItems = Enumerable.Range(0, 5).Select(i => JsonSerializer.SerializeToElement(new
            {
                id = $"d-{i}",
                task = $"Direct {i}",
                outcome = "completed",
                createdAt = (double)(todayBaseUnix + 5000 - i * 100),
            })).ToArray(),
            VerifyHistoryResponder = queryStr =>
            {
                driftCalls++;
                var q = System.Web.HttpUtility.ParseQueryString(queryStr);
                var off = int.Parse(q["offset"] ?? "0", CultureInfo.InvariantCulture);
                var lim = int.Parse(q["limit"] ?? "20", CultureInfo.InvariantCulture);
                return JsonSerializer.SerializeToElement(new
                {
                    available = true,
                    revision = driftCalls, // changes on every chunk read
                    total = 10,
                    offset = off,
                    limit = lim,
                    items = new[]
                    {
                        new
                        {
                            historyKind = "verify",
                            id = $"verify:drift-{off}",
                            task = "Drift",
                            outcome = "completed",
                            createdAt = (double)(todayBaseUnix + 4950 - off * 100),
                            createdLocal = DateTimeOffset.FromUnixTimeSeconds(todayBaseUnix + 4950 - off * 100).ToLocalTime().ToString("O", CultureInfo.InvariantCulture),
                        },
                    },
                    counts = new { completed = 10, failed = 0, cancelled = 0 },
                    days = Array.Empty<object>(),
                    groups = Array.Empty<object>(),
                });
            },
        };
        using var driftClient = new RouterMonitorClient(interleavedHandler);
        var driftSnap = driftClient.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Throws<InvalidDataException>(() => driftClient.HistoryPageAsync(driftSnap, "all", "finished", "all", "", 3, limit: 2).GetAwaiter().GetResult());

        // 14. F11: Unavailable overview with empty slots:[] on legacy monitor (no workspaceRole) MUST NOT wipe retained VerifySlotRegistry or history slot scope.
        var zeSlotKey = new string('7', 64);
        const string zeSlotPath = @"D:\unity\projects\_workspaces\ZE_Host_01";
        var legacyNoRoleCatalog = JsonSerializer.SerializeToElement(new[]
        {
            new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            new { key = headlessKey, name = "POB_Headless", projectPath = headlessPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            new { key = zeSlotKey, name = "ZE_Host_01", projectPath = zeSlotPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
        });
        var validZeOverview = JsonSerializer.SerializeToElement(new
        {
            available = true,
            updatedAt = nowUnix,
            counts = new { queued = 0 },
            slots = new object[]
            {
                new { slotId = "POB_Headless", displayLabel = "POB 无头", projectPath = headlessPath, editorMode = "batchmode", state = "clean" },
                new { slotId = "ZE_Host_01", displayLabel = "ZE 01", projectPath = zeSlotPath, editorMode = "batchmode", state = "clean" },
            },
        });
        var goodRegistry = VerifySlotRegistry.Merge(VerifySlotRegistry.Empty, validZeOverview, legacyNoRoleCatalog);
        var emptyUnavailableOverview = JsonSerializer.SerializeToElement(new { available = false, slots = Array.Empty<object>() });
        var badTypeOverview = JsonSerializer.SerializeToElement(new { available = true, slots = 1, counts = new { queued = 0 } });
        var preserved1 = VerifySlotRegistry.Merge(goodRegistry, emptyUnavailableOverview, legacyNoRoleCatalog);
        var preserved2 = VerifySlotRegistry.Merge(goodRegistry, badTypeOverview, legacyNoRoleCatalog);
        var unavailableSnap = serverAll with { Projects = legacyNoRoleCatalog, VerifyOverview = emptyUnavailableOverview, VerifyFetchOutcome = VerifyFetchOutcome.TransientFailure };
        var scopeZe = VerifyHistory.ResolveScope(unavailableSnap, zeSlotKey, preserved1);
        var scopeHeadless = VerifyHistory.ResolveScope(unavailableSnap, headlessKey, preserved2);
        Check(preserved1.Slots.Count == 2 && preserved2.Slots.Count == 2
            && scopeZe.ToQueryValue() == "slot:ZE_Host_01"
            && scopeHeadless.ToQueryValue() == "slot:POB_Headless",
            "F11: Invalid/unavailable overview containing slots:[] never wipes retained VerifySlotRegistry or degrades slot history scope");

        // 15. F13: snapshotVersion drift with identical revision and total MUST fail chunk consistency check.
        var snapVerCalls = 0;
        using var snapVerHandler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            AdvertiseVerifyHistory = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 5, legacyTasks = 0 },
            }),
            HistoryItems = Enumerable.Range(0, 5).Select(i => JsonSerializer.SerializeToElement(new
            {
                id = $"sv-d-{i}",
                task = $"Direct {i}",
                outcome = "completed",
                createdAt = (double)(todayBaseUnix + 5000 - i * 100),
            })).ToArray(),
            VerifyHistoryResponder = queryStr =>
            {
                snapVerCalls++;
                var q = System.Web.HttpUtility.ParseQueryString(queryStr);
                var off = int.Parse(q["offset"] ?? "0", CultureInfo.InvariantCulture);
                var lim = int.Parse(q["limit"] ?? "20", CultureInfo.InvariantCulture);
                return JsonSerializer.SerializeToElement(new
                {
                    available = true,
                    revision = 4, // constant business revision
                    snapshotVersion = snapVerCalls % 2 == 0 ? "sv-reprojected-b" : "sv-reprojected-a",
                    total = 10,
                    offset = off,
                    limit = lim,
                    items = new[]
                    {
                        new
                        {
                            historyKind = "verify",
                            id = $"verify:sv-{off}",
                            task = "Alpha",
                            outcome = "completed",
                            createdAt = (double)(todayBaseUnix + 4950 - off * 100),
                            createdLocal = DateTimeOffset.FromUnixTimeSeconds(todayBaseUnix + 4950 - off * 100).ToLocalTime().ToString("O", CultureInfo.InvariantCulture),
                        },
                    },
                    counts = new { completed = 10, failed = 0, cancelled = 0 },
                    days = Array.Empty<object>(),
                    groups = Array.Empty<object>(),
                });
            },
        };
        using var snapVerClient = new RouterMonitorClient(snapVerHandler);
        var snapVerSnap = snapVerClient.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Throws<InvalidDataException>(() => snapVerClient.HistoryPageAsync(snapVerSnap, "all", "finished", "all", "", 3, limit: 2).GetAwaiter().GetResult());

        // 16. F14: Bare { available: true } rejected; empty total=0 preserves metadata; OverviewHistoryPageAsync rejects mismatched all/primary versions;
        //     RouterMonitorForm binds cache signature to actual returned revision and schedules short lag retry (< 60s).
        serverHandler.VerifyHistoryFailureMode = "bare_available";
        Throws<InvalidDataException>(() => serverClient.HistoryPageAsync(serverAll, "all", "finished", todayKey, "", 0, limit: 20).GetAwaiter().GetResult());
        serverHandler.VerifyHistoryFailureMode = "none";

        var savedVerifyResp = serverHandler.VerifyHistoryResponder;
        serverHandler.VerifyHistoryResponder = _ => JsonSerializer.SerializeToElement(new
        {
            available = true,
            revision = 10L,
            snapshotVersion = "sv-empty-10",
            asOf = (double)nowUnix,
            stale = true,
            total = 0,
            offset = 0,
            limit = 20,
            items = Array.Empty<object>(),
            counts = new { completed = 0, failed = 0, cancelled = 0 },
            days = Array.Empty<object>(),
            groups = Array.Empty<object>(),
        });
        var emptyWithMeta = serverClient.HistoryPageAsync(serverAll, "all", "finished", todayKey, "", 0, limit: 20).GetAwaiter().GetResult();
        Check(RouterJson.Text(emptyWithMeta, "verifySnapshotVersion") == "sv-empty-10"
            && RouterJson.Text(emptyWithMeta, "verifyRevision") == "10"
            && RouterJson.Boolean(emptyWithMeta, "verifyStale"),
            "F14a: Empty total=0 Verify history preserves verifySnapshotVersion, verifyRevision, and verifyStale metadata");

        // Mismatched snapshotVersion between all and primary must drop primaryHistory from cache.
        serverHandler.VerifyHistoryResponder = queryStr =>
        {
            var q = System.Web.HttpUtility.ParseQueryString(queryStr);
            var isAll = string.Equals(q["scope"], "all", StringComparison.Ordinal);
            return JsonSerializer.SerializeToElement(new
            {
                available = true,
                revision = isAll ? 11L : 10L,
                snapshotVersion = isAll ? "sv-11" : "sv-10",
                stale = false,
                total = 0,
                offset = 0,
                limit = 20,
                items = Array.Empty<object>(),
                counts = new { completed = 0, failed = 0, cancelled = 0 },
                days = Array.Empty<object>(),
                groups = Array.Empty<object>(),
            });
        };
        var (allVerPage, mismatchedPrimary) = serverClient.OverviewHistoryPageAsync(serverAll, Fixture.Project, "all", "finished", todayKey, "", 20).GetAwaiter().GetResult();
        Check(RouterJson.Text(allVerPage, "verifySnapshotVersion") == "sv-11" && mismatchedPrimary is null,
            "F14b: OverviewHistoryPageAsync drops primaryHistory when all and primary snapshotVersion/revision diverge");
        serverHandler.VerifyHistoryResponder = savedVerifyResp;

        // Cache signature binds to actual returned revision (10) rather than overview historyRevision (11), and retries after 2s lag window.
        var lagClock = DateTimeOffset.UtcNow;
        var backendHistoryRev = 10L;
        using var lagHistHandler = new Fixture
        {
            Empty = true,
            EmptyQueue = true,
            AdvertiseVerifyOverview = true,
            AdvertiseVerifyHistory = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
            }),
            VerifyOverviewPayload = JsonSerializer.SerializeToElement(new
            {
                available = true,
                updatedAt = lagClock.ToUnixTimeSeconds(),
                daemonHeartbeatAt = lagClock.ToUnixTimeSeconds(),
                historyRevision = 11L,
                counts = new { queued = 0, running = 0, blockedSlots = 0, completed = 11, failed = 0, cancelled = 0 },
                slots = new object[] { new { slotId = "POB_Headless", displayLabel = "POB 无头", projectPath = headlessPath, editorMode = "batchmode", state = "clean" } },
                active = Array.Empty<object>(),
                queued = Array.Empty<object>(),
                recent = Array.Empty<object>(),
            }),
            VerifyHistoryResponder = _ => JsonSerializer.SerializeToElement(new
            {
                available = true,
                revision = backendHistoryRev,
                snapshotVersion = $"sv-{backendHistoryRev}",
                stale = false,
                total = 1,
                offset = 0,
                limit = 20,
                items = new[]
                {
                    new
                    {
                        historyKind = "verify",
                        id = $"verify:rev-{backendHistoryRev}",
                        task = $"POB 无头 · run-rev-{backendHistoryRev}",
                        outcome = "completed",
                        cleanupVerified = true,
                        createdAt = (double)(todayBaseUnix + 500 + backendHistoryRev),
                        createdLocal = DateTimeOffset.FromUnixTimeSeconds(todayBaseUnix + 500 + backendHistoryRev).ToLocalTime().ToString("O", CultureInfo.InvariantCulture),
                    },
                },
                counts = new { completed = 1, failed = 0, cancelled = 0 },
                days = new[] { new { date = todayKey, total = 1, counts = new { completed = 1, failed = 0, cancelled = 0, pending = 0 } } },
                groups = Array.Empty<object>(),
            }),
        };
        using (var lagHistForm = new RouterMonitorForm(new RouterMonitorClient(lagHistHandler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = FormStartPosition.Manual, Location = new(-30000, -30000) })
        {
            lagHistForm.NowUtc = () => lagClock;
            lagHistForm.ConfigureFor(new Rectangle(area.X + 400, area.Bottom, 48, 44), true, 1f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
            lagHistForm.Show();
            Pump(lagHistForm.SetDetailsAsync(true));
            Pump(lagHistForm.RefreshViewAsync());
            var lagSummaryLabel = AllControls(lagHistForm).OfType<Label>().Single(l => l.AccessibleDescription?.Contains("记录快照") == true);
            Check(lagHistForm.IsHistoryLagging
                && lagHistForm.LastHistorySignature.EndsWith("|rev:10|snap:sv-10", StringComparison.Ordinal)
                && lagHistForm.LastHistorySnapshotVersion == "sv-10"
                && lagSummaryLabel.Text.Contains("延迟"),
                "F14c: History cache binds actual returned revision (10) and snapshotVersion (sv-10) instead of request-time overview revision (11)");

            // Advance only 3s (well under 10s retry and 60s refresh) after watcher catches up to rev 11.
            backendHistoryRev = 11L;
            lagClock = lagClock.AddSeconds(3);
            Pump(lagHistForm.RefreshViewAsync());
            Check(!lagHistForm.IsHistoryLagging
                && lagHistForm.LastHistorySignature.EndsWith("|rev:11|snap:sv-11", StringComparison.Ordinal)
                && lagHistForm.LastHistorySnapshotVersion == "sv-11"
                && !lagSummaryLabel.Text.Contains("延迟"),
                "F14d: Lagging history triggers short-interval retry (3s) and converges immediately to revision 11 without waiting 60s");
            lagHistForm.Close();
        }

        // 17. F18: Interleaved mixed-history deep pagination is linear O(N) (not O(N^2)) and stops immediately on cancellation.
        const int deepCount = 500;
        var deepDirectRows = Enumerable.Range(0, deepCount).Select(i => JsonSerializer.SerializeToElement(new
        {
            id = $"dd-{i:0000}",
            task = $"Direct Deep {i}",
            outcome = "completed",
            createdAt = (double)(todayBaseUnix + 100_000 - i * 20), // even timestamps: 100000, 99980, ...
        })).ToArray();
        var deepVerifyRows = Enumerable.Range(0, deepCount).Select(i => JsonSerializer.SerializeToElement(new
        {
            historyKind = "verify",
            id = $"verify:dv-{i:0000}",
            task = $"Verify Deep {i}",
            outcome = "completed",
            cleanupVerified = true,
            createdAt = (double)(todayBaseUnix + 99_990 - i * 20), // interleaved odd timestamps: 99990, 99970, ...
            createdLocal = DateTimeOffset.FromUnixTimeSeconds(todayBaseUnix + 99_990 - i * 20).ToLocalTime().ToString("O", CultureInfo.InvariantCulture),
        })).ToArray();
        using var deepHandler = new Fixture
        {
            Empty = true,
            EmptyQueue = true,
            AdvertiseVerifyOverview = true,
            AdvertiseVerifyHistory = true,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = Fixture.Project, name = "POB", projectPath = pobPath, mode = "direct", pending = 0, running = false, recorded = deepCount, legacyTasks = 0 },
            }),
            HistoryItems = deepDirectRows,
            VerifyHistoryResponder = queryStr =>
            {
                var q = System.Web.HttpUtility.ParseQueryString(queryStr);
                var off = int.Parse(q["offset"] ?? "0", CultureInfo.InvariantCulture);
                var lim = int.Parse(q["limit"] ?? "20", CultureInfo.InvariantCulture);
                return JsonSerializer.SerializeToElement(new
                {
                    available = true,
                    revision = 99L,
                    snapshotVersion = "sv-deep-99",
                    total = deepVerifyRows.Length,
                    offset = off,
                    limit = lim,
                    items = deepVerifyRows.Skip(off).Take(lim).ToArray(),
                    counts = new { completed = deepVerifyRows.Length, failed = 0, cancelled = 0 },
                    days = Array.Empty<object>(),
                    groups = Array.Empty<object>(),
                });
            },
        };
        using var deepClient = new RouterMonitorClient(deepHandler);
        var deepSnap = deepClient.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        deepHandler.Routes.Clear();
        var deepPage = deepClient.HistoryPageAsync(deepSnap, "all", "finished", "all", "", offset: 400, limit: 20).GetAwaiter().GetResult();
        var deepDirectCalls = deepHandler.Routes.Count(r => r.AbsolutePath == "/api/history");
        var deepItems = RouterJson.Rows(deepPage, "items").Select(r => RouterJson.Text(r, "id")).ToArray();
        // With target = 420: linear prefix reads directHead (1) + ceil(420/100) = 5 chunks = 6 total /api/history requests (O(N), vs 16+ O(N^2)).
        // Global interleaved index 400 = direct index 200 (dd-0200), index 401 = verify index 200 (verify:dv-0200), ...
        Check(RouterJson.Integer(deepPage, "total") == 1000
            && deepItems.Length == 20
            && deepItems[0] == "dd-0200" && deepItems[1] == "verify:dv-0200" && deepItems[19] == "verify:dv-0209"
            && deepDirectCalls <= 7,
            $"F18a: Deep interleaved pagination uses linear O(N) Direct reads (actual /api/history calls={deepDirectCalls}) and preserves exact order");

        // Cancellation stops deep pagination with zero subsequent requests.
        using var cancelCts = new CancellationTokenSource();
        var callsAfterCancel = 0;
        var canceled = false;
        deepHandler.OnRequest = uri =>
        {
            if (canceled) callsAfterCancel++;
            else if (uri.AbsolutePath == "/api/verify/history" && deepHandler.Routes.Count >= 3)
            {
                canceled = true;
                cancelCts.Cancel();
            }
        };
        deepHandler.Routes.Clear();
        Throws<OperationCanceledException>(() => deepClient.HistoryPageAsync(deepSnap, "all", "finished", "all", "", offset: 400, cancellationToken: cancelCts.Token, limit: 20).GetAwaiter().GetResult());
        deepHandler.OnRequest = null;
        Check(callsAfterCancel == 0, $"F18b: Canceled deep pagination issues zero follow-up requests (afterCancel={callsAfterCancel})");
    }
}
