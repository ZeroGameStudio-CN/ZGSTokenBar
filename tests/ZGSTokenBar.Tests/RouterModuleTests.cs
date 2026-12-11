using System.Drawing;
using System.Drawing.Imaging;
using System.Diagnostics;
using System.Net;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Plugin.Router;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Core;
using ZGSTokenBar.Host;

internal static class RouterModuleTests
{
    internal static void Run()
    {
        ProjectOrdering();
        PopoverInteraction();
        TaskHeading();
        HistoryBuffer();
        FinishedHistory();
        DirectCoreHistory();
        PagingReads();
        QueuePriorityRows();
        IndependentPaneRefresh();
        WheelPaging();
        RefusalTiming();
        ExpandedSummary();
        MultiProjectQueueSummary();
        AllProjectPages();
        AllProjectSnapshotSkipsKnownIdleViews();
        AllProjectPagesSkipIdleQueuesAndEmptyHistory();
        HiddenWarmUpSkipsRepeatedHistoryLoops();
        WarmAllProjectsHistoryOpensAndPages();
        EditorWindowVisibilityAcrossBarAndPanel();
        LocalQueueUnavailable();
        TimeoutStaysVisibleAndDistinctFromDisconnect();
        QueueBadgeDigits();
        QueueRefreshRecovery();
        OwnedFontScaling();
        DailyThroughputSummary();
        CrossProjectSlotOverlap();
        DailyDurationBreakdown();
        VerifyPoolOverview();
        using var handler = new Fixture();
        using var client = new RouterMonitorClient(handler);
        var snapshot = client.SnapshotAsync().GetAwaiter().GetResult();
        Check(snapshot.ProjectKey == Fixture.Project && snapshot.IsFresh(DateTimeOffset.UtcNow), "Exact project and fresh observation");
        Check(handler.Routes.All(uri => uri.Host == "127.0.0.1" && uri.Port == 18761), "Fixed loopback only");
        var queue = client.QueueAsync(snapshot.ProjectKey, 20).GetAwaiter().GetResult();
        Check(RouterJson.Integer(queue, "offset") == 20 && RouterJson.Rows(queue, "items").Count() == 20, "Queue page beyond first");
        var compactQueue = client.QueueAsync(snapshot.ProjectKey, 2, limit: 2).GetAwaiter().GetResult();
        Check(RouterJson.Rows(compactQueue, "items").Count() == 2 && handler.Routes.Last().Query.Contains("limit=2"), "Visible queue page is bounded at the API");
        Throws<ArgumentOutOfRangeException>(() => client.QueueAsync(snapshot.ProjectKey, 0, limit: 101).GetAwaiter().GetResult());
        client.HistoryAsync(Fixture.Project, "playmode", "failed", "2026-10-27", "测试 & x", 25).GetAwaiter().GetResult();
        var query = handler.Routes.Last().Query;
        Check(query.Contains("offset=25") && query.Contains("outcome=failed") && query.Contains("%26"), "History filter and pagination binding");
        var csv = client.ExportAsync(Fixture.Project).GetAwaiter().GetResult();
        Check(csv.Contains("original-request"), "Original CSV export");

        client.ControlAsync(snapshot, new string('a', 32), "cancel", new string('b', 64), queuedOnly: true).GetAwaiter().GetResult();
        Check(handler.Posts == 1 && handler.LastControl is { } body && RouterJson.Boolean(body, "queuedOnly")
            && RouterJson.Text(body, "instanceId") == snapshot.InstanceId && RouterJson.IsHex(RouterJson.Text(body, "intentId"), 32), "Exact original control envelope");
        handler.LoseControlReply = true;
        Throws<HttpRequestException>(() => client.ControlAsync(snapshot, new string('a', 32), "release").GetAwaiter().GetResult());
        Check(handler.Posts == 2, "Lost control is never automatically retried");
        Throws<InvalidOperationException>(() => client.ControlAsync(snapshot with { ReceivedAt = DateTimeOffset.UtcNow.AddMinutes(-1) },
            new string('a', 32), "release").GetAwaiter().GetResult());
        Check(handler.Posts == 2, "Stale controls never leave the client");

        handler.OldApi = true;
        Throws<RouterCompatibilityException>(() => client.SnapshotAsync().GetAwaiter().GetResult());
        handler.OldApi = false; handler.WrongProject = true;
        Throws<InvalidDataException>(() => client.SnapshotAsync().GetAwaiter().GetResult());
        handler.WrongProject = false; handler.Stale = true;
        Check(!client.SnapshotAsync().GetAwaiter().GetResult().IsFresh(DateTimeOffset.UtcNow), "Old observations cannot become idle/current");
        handler.Stale = false; handler.Oversized = true;
        Throws<InvalidDataException>(() => client.SnapshotAsync().GetAwaiter().GetResult());
    }

    private static void TaskHeading()
    {
        const string original = "POB.Tests.Runtime.DesktopAspectLockTemporaryVerification.BootToBase_ThenVerifyScenario";
        var heading = RouterTaskPresentation.Heading(original);
        Check(heading.Title == "Boot To Base · Then Verify Scenario" && heading.Context == "Desktop Aspect Lock Temporary Verification"
            && heading.Original == original, "Current task is readable while retaining its exact identity");
        Check(RouterTaskPresentation.Heading("2/3 · POB.Fixture(\"a.b\").RunHTTPTest(1.5)").Title == "2/3 · Run HTTP Test(1.5)", "Stage and dotted parameters are preserved");
        Check(RouterTaskPresentation.Heading("D:/scripts/author-install-r2.py").Title == "author-install-r2.py", "Script file names are not treated as namespaces");
        Check(RouterTaskPresentation.Heading("编译").Title == "编译" && RouterTaskPresentation.Heading("—").Title == "暂无正在执行的任务", "Plain and idle task headings");
        Check(RouterTaskPresentation.Source("pro2 · \n" + new string('长', 100)).Length == 72, "Long source is one bounded line");
        const string versionTitle = "校对 v0.8.0.8 读档表现";
        Check(RouterTaskPresentation.Heading(versionTitle).Title == versionTitle
            && RouterTaskPresentation.Heading("UI 1.5 倍下对齐").Title == "UI 1.5 倍下对齐",
            "Dots in ordinary titles do not truncate the task");
        Check(RouterTaskPresentation.Source("pro1 · [$sample](C:/tools/SKILL.md) 校对读档表现") == "pro1 · 校对读档表现"
            && RouterTaskPresentation.Source("pro2 · ## Referenced chats with Codex: [partial") == "pro2 · 引用对话"
            && RouterTaskPresentation.Source("pro2 · [$sample](C:/truncated") == "pro2 · 技能引用"
            && RouterTaskPresentation.Source("direct") == "来源未绑定"
            && RouterTaskPresentation.Source("01a22701-c213-7e80-85f4-39131fd4a784") == "会话 01a22701"
            && RouterTaskPresentation.Source("pro2 · 01a22701-c213-7e80-85f4-39131fd4a784") == "pro2 · 会话 01a22701",
            "Source captions conceal harness metadata, normalize legacy direct fallback, and preserve short session prefixes");
    }

    private static void RefusalTiming()
    {
        using var form = new RouterMonitorForm(new RouterMonitorClient(new Fixture { PreflightRefusal = true }), observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Show(); Pump(form.RefreshViewAsync());
        var grid = AllControls(form).OfType<RouterGrid>().Single(table => table.Columns.Count == 6);
        Check(grid.Rows[0].Cells[3].Value?.ToString() == "派发前拒绝", "Starter refusals are distinct from assertion failures");
        Check(grid.Columns[4].HeaderText == "占用" && grid.Rows[0].Cells[4].ToolTipText.Contains("原生操作未执行")
            && grid.Rows[0].Cells[4].ToolTipText.Contains("派发恢复等待 2999s"), "Occupied time remains visible with the known preflight/recovery split");
        form.Close();
    }

    private static void DirectCoreHistory()
    {
        Fixture CreateFixture() => new()
        {
            ProjectCatalog = JsonSerializer.SerializeToElement(new[] {
                new { key = Fixture.Project, name = "Direct", engine = "direct-core", recorded = 1 },
                new { key = new string('e', 64), name = "Legacy", engine = "", recorded = 2 },
            }),
            HistoryItems = [JsonSerializer.SerializeToElement(new { id = "1", outcome = "completed", createdLocal = "2026-01-01T00:00:00Z" }),
                JsonSerializer.SerializeToElement(new { id = "0", outcome = "pending", createdLocal = "2028-01-01T00:00:00Z" })],
        };
        using var handler = CreateFixture();
        using var client = new RouterMonitorClient(handler);
        var single = client.HistoryAsync(Fixture.Project, "all", "finished", "all", "", 0).GetAwaiter().GetResult();
        var direct = RouterJson.Rows(single, "items").Single();
        Check(RouterJson.HistoryTask(direct) == "compile" && DateTimeOffset.Parse(RouterJson.HistoryCreatedLocal(direct)).ToUnixTimeMilliseconds() == 1794688800250,
            "Direct Core terminal history supplies Unix seconds and mode for the native row");
        var both = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0).GetAwaiter().GetResult();
        var rows = RouterJson.Rows(both, "items").ToArray();
        Check(rows.Length == 2 && RouterJson.Text(rows[0], "projectName") == "Direct" && RouterJson.Text(rows[1], "id") == "1"
            && RouterJson.Field(both, "counts").ValueKind == JsonValueKind.Undefined,
            "Mixed histories sort by submission time, exclude legacy pending rows and do not invent result counts.");
        var success = client.HistoryAsync(Fixture.Project, "all", "completed", "all", "", 0).GetAwaiter().GetResult();
        Check(RouterJson.Integer(success, "total") == 1 && handler.Routes.Last().Query.Contains("outcome=completed"),
            "An explicit outcome is preserved on Direct Core.");

        foreach (var project in new[] { Fixture.Project, RouterMonitorClient.AllProjects })
        {
            using var filterHandler = CreateFixture();
            using var form = new RouterMonitorForm(new RouterMonitorClient(filterHandler), observe: false, initialProject: project) { Opacity = 0 };
            form.ConfigureFor(new(-29400, -27800, 52, 52), true, 1,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new(-30000, -30000, 3840, 2160));
            form.Show();
            Pump(form.RefreshViewAsync());
            if (project == RouterMonitorClient.AllProjects)
                Pump(form.SelectTabAsync(RouterMonitorTab.QueueAndHistory));
            var date = AllControls(form).OfType<System.Windows.Forms.ComboBox>().Single(combo => combo.AccessibleName == "日期");
            var choose = date.Items.Cast<object>().Single(option => option.ToString() == "指定日期…");
            var previous = date.SelectedItem;
            var readCount = filterHandler.Routes.Count;
            date.SelectedItem = choose;
            Pump(form.ApplyHistoryFiltersAsync(_ => null));
            Check(Equals(date.SelectedItem, previous) && filterHandler.Routes.Count == readCount,
                "Canceling a date selection preserves the previous filter and sends no request.");

            var historicalDay = new DateOnly(2026, 11, 12);
            date.SelectedItem = choose;
            Pump(form.ApplyHistoryFiltersAsync(_ => historicalDay));
            Check(filterHandler.Routes.Last(uri => uri.AbsolutePath == "/api/history").Query.Contains("day=2026-11-12")
                && date.SelectedItem?.ToString()?.StartsWith("2026-11-12", StringComparison.Ordinal) == true,
                "Direct Core and mixed history can query a custom date without daily metadata.");
            form.Close();
        }
    }

    private static void AllProjectPages()
    {
        using var handler = TwoActiveProjects();
        using var client = new RouterMonitorClient(handler);
        var all = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Check(all.ProjectKey == RouterMonitorClient.AllProjects && all.QueuedCount == 82
            && RouterJson.Integer(all.View, "activeCount") == 2 && RouterJson.Text(all.View, "requestId").Length == 0,
            "All-project overview sums observations without inventing a controllable current request");
        var queue = client.QueueAsync(RouterMonitorClient.AllProjects, 3, limit: 5).GetAwaiter().GetResult();
        Check(RouterJson.Rows(queue, "items").Count() == 5 && RouterJson.Integer(queue, "total") == 82
            && RouterJson.Rows(queue, "items").All(row => RouterJson.IsHex(RouterJson.Text(row, "projectKey"), 64)),
            "The global queue page stays bounded and retains each request's concrete project identity");
        var history = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 120, limit: 30).GetAwaiter().GetResult();
        Check(RouterJson.Rows(history, "items").Count() == 30 && RouterJson.Integer(history, "total") == 152
            && !RouterJson.Rows(history, "groups").Any(),
            "Global history pages merge project prefixes without fabricating a merged P95");
        Throws<ArgumentException>(() => client.ControlAsync(all, new string('b', 32), "cancel").GetAwaiter().GetResult());
        Check(handler.Posts == 0, "An all-project observation cannot be used as execution authority");
        using var form = new RouterMonitorForm(client, observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Show();
        Pump(form.RefreshViewAsync());
        Check(form.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects,
            "The native Router panel defaults to the complete project scope");
        var active = AllControls(form).OfType<RouterGrid>().Single(grid => grid.AccessibleName == "当前项目任务");
        Check(active.Visible && active.Rows.Count == 2
            && Equals(active.Rows[0].Cells["project"].Value, "POB") && Equals(active.Rows[0].Cells["elapsed"].Value, "用时 1:25")
            && Equals(active.Rows[1].Cells["project"].Value, "P5") && Equals(active.Rows[1].Cells["elapsed"].Value, "用时 2:46")
            && active.Rows[1].Cells["elapsed"].ToolTipText.Contains("本次观察 0:14"),
            "All projects shows each current task's clock and progress without merging their titles");
        handler.ProjectViews[new string('e', 64)] = SecondActiveProject("2:49");
        Pump(form.RefreshViewAsync());
        Check(Equals(active.Rows[1].Cells["elapsed"].Value, "用时 2:49"), "A new observation advances the right project's clock");
        handler.ProjectViews[new string('e', 64)] = SecondActiveProject(null);
        Pump(form.RefreshViewAsync());
        Check(Equals(active.Rows[0].Cells["elapsed"].Value, "用时 1:25") && Equals(active.Rows[1].Cells["elapsed"].Value, "用时 —"),
            "A missing clock remains unknown independently of other projects");
        form.ApplySnapshot(form.Snapshot! with { ReceivedAt = DateTimeOffset.UtcNow.AddMinutes(-1) });
        Check(Equals(active.Rows[0].Cells["elapsed"].Value, "用时 —") && form.FreshnessText.Contains("未确认"),
            "Stale observations cannot present cached values as live clocks");
        Pump(form.SelectProjectAsync(Fixture.Project));
        Check(form.Snapshot?.ProjectKey == Fixture.Project && !active.Visible
            && AllControls(form).OfType<System.Windows.Forms.Label>().Any(label => label.Visible && label.Text == "用时 1:25"),
            "A project filter restores the original exact-project route and clock");
    }

    private static void AllProjectSnapshotSkipsKnownIdleViews()
    {
        using var handler = new Fixture();
        var firstIdle = 1.ToString("x64");
        var handoff = new string('b', 64);
        JsonElement Catalog(bool firstIdleHasWork) => JsonSerializer.SerializeToElement(
            Enumerable.Range(1, 31).Select(index => new
            {
                key = index.ToString("x64"), name = $"Project {index}", mode = "direct",
                pending = index == 1 && firstIdleHasWork ? 1 : 0, running = index == 1 && firstIdleHasWork, legacyTasks = 0,
            })
            .Append(new { key = Fixture.Project, name = "POB", mode = "direct", pending = 42, running = true, legacyTasks = 0 })
            .Append(new { key = handoff, name = "Handoff", mode = "handoff", pending = 0, running = false, legacyTasks = 1 }));
        handler.ProjectCatalog = Catalog(false);
        handler.UnavailableProject = firstIdle;
        handler.ProjectViews[handoff] = JsonSerializer.SerializeToElement(new
        {
            projectKey = handoff, observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            requestId = "", queuedCount = 0, tone = "warning",
        });
        using var client = new RouterMonitorClient(handler);
        var snapshot = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        var requests = handler.Routes.Where(uri => uri.AbsolutePath == "/api/view").Select(uri => uri.Query).ToArray();
        Check(snapshot.Projects.GetArrayLength() == 33 && snapshot.QueuedCount == 41 && snapshot.ActiveProjects.Count == 1
            && RouterJson.Text(snapshot.View, "tone") == "warning",
            "Using the idle catalog rows retains the project selector, queue count and handoff warning");
        Check(requests.Length == 2 && requests.Contains("?project=" + Fixture.Project) && requests.Contains("?project=" + handoff),
            "The all-project snapshot reads active and handoff views, skipping 31 confirmed idle queues");

        handler.ProjectCatalog = Catalog(true);
        handler.UnavailableProject = null;
        var refreshed = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Check(refreshed.ActiveProjects.Count == 2
            && handler.Routes.Any(uri => uri.AbsolutePath == "/api/view" && uri.Query == "?project=" + firstIdle),
            "A formerly idle project is read on the first refresh whose catalog shows new work");
    }

    private static Fixture TwoActiveProjects()
    {
        var second = new string('e', 64);
        var handler = new Fixture { ProjectCatalog = JsonSerializer.SerializeToElement(new[] {
            new { key = Fixture.Project, name = "POB", pending = 2, recorded = 76 },
            new { key = second, name = "ZGSProject_5", pending = 1, recorded = 76 },
        }) };
        handler.ProjectViews[second] = SecondActiveProject("2:46");
        return handler;
    }

    private static void AddSlotDetails(Fixture handler, string project, long startMs, int[] ranges, params string[] tasks)
    {
        handler.HistorySlotDetails[project] = JsonSerializer.SerializeToElement(new
        {
            startMs, ranges,
            withoutCli = tasks.Select((task, index) => new
            {
                id = new string(project[0], 31) + index,
                task, createdAt = startMs / 1000d + index, createdLocal = "2026-11-26T18:16:27+08:00",
                outcome = "failed", occupiedSeconds = 16.921,
            }),
        });
    }

    private static void CrossProjectSlotOverlap()
    {
        using var handler = TwoActiveProjects();
        var regular = handler.ProjectCatalog!.Value.EnumerateArray().ToArray();
        var third = new string('a', 64);
        var adjacent = new string('f', 64);
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(regular.Concat(new[]
        {
            JsonSerializer.SerializeToElement(new { key = third, name = "Third", recorded = 76 }),
            JsonSerializer.SerializeToElement(new { key = adjacent, name = "Adjacent", recorded = 76 }),
        }));
        AddSlotDetails(handler, Fixture.Project, 1_000, [0, 10_000, 10_000, 5_000], "snapshot.py");
        AddSlotDetails(handler, regular[1].GetProperty("key").GetString()!, 6_000, [0, 10_000], "apply.py");
        AddSlotDetails(handler, third, 8_000, [0, 4_000]);
        AddSlotDetails(handler, adjacent, 16_000, [0, 5_000]);
        using var client = new RouterMonitorClient(handler);
        JsonElement Read() => RouterJson.Field(client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0,
            limit: 1).GetAwaiter().GetResult(), "slotDetails");
        var details = Read();
        Check(RouterJson.Number(details, "wallSeconds") == 25 && RouterJson.Number(details, "parallelSeconds") == 6
            && RouterJson.Number(details, "savedSeconds") == 9
            && RouterJson.Rows(details, "parallelProjects").Select(row => row.GetString()).SequenceEqual(new[] { "POB", "Third", "ZGSProject_5" }),
            "Concurrent slots exclude touching endpoints, and three-way overlap saves two slots per second");
        Check(RouterJson.Rows(details, "withoutCli").Select(row => RouterJson.Text(row, "task")).SequenceEqual(new[] { "apply.py", "snapshot.py" }),
            "A one-row history page still returns matching tasks from both projects in time order");
        handler.HistoryTotal = 130;
        var readsBeforePage = handler.Routes.Count;
        var later = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 110,
            limit: 1).GetAwaiter().GetResult();
        Check(RouterJson.Number(RouterJson.Field(later, "slotDetails"), "savedSeconds") == 9
            && handler.Routes.Skip(readsBeforePage).Count(uri => uri.Query.Contains("slot_details=true")) == 4,
            "Paging across multiple windows asks for the timeline only once per project");
        AddSlotDetails(handler, third, 8_000, [0]);
        details = Read();
        Check(RouterJson.Number(details, "savedSeconds") is null && RouterJson.Rows(details, "withoutCli").Count() == 2,
            "Incomplete slot intervals preserve warning details without publishing a partial saving");
        AddSlotDetails(handler, third, 8_000, [0, 0]);
        AddSlotDetails(handler, Fixture.Project, 1_000, [0, 5_000], "zero-overlap.py");
        AddSlotDetails(handler, regular[1].GetProperty("key").GetString()!, 7_000, [0, 5_000]);
        AddSlotDetails(handler, third, 13_000, [0, 5_000]);
        AddSlotDetails(handler, adjacent, 19_000, [0, 5_000]);
        var noOverlapPage = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 1).GetAwaiter().GetResult();
        var noOverlap = RouterTaskPresentation.HistoryDetails(noOverlapPage, allProjects: true, withoutCliCount: 1);
        Check(noOverlap.ParallelProjects == "无重叠" && noOverlap.SavedTime == ""
            && noOverlap.WithoutCliTooltip.Contains("zero-overlap.py") && noOverlap.WithoutCliTooltip.Contains("点击筛选这些任务"),
            "Zero cross-project overlap hides saved time and 1-to-8 missing CLI lists include click hint");

        var singlePage = client.HistoryAsync(Fixture.Project, "all", "finished", "all", "", 0, limit: 1).GetAwaiter().GetResult();
        var singleSlot = RouterJson.Field(singlePage, "slotDetails");
        Check(singleSlot.TryGetProperty("withoutCli", out _)
            && !singleSlot.TryGetProperty("ranges", out _) && !singleSlot.TryGetProperty("startMs", out _),
            "Single-project history strips unused interval arrays before buffering");
        var singleDetails = RouterTaskPresentation.HistoryDetails(singlePage, allProjects: false, withoutCliCount: 1);
        Check(singleDetails.ParallelProjects == "单项目串行" && singleDetails.SavedTime == ""
            && singleDetails.WithoutCliTooltip.Contains("zero-overlap.py") && singleDetails.WithoutCliTooltip.Contains("点击筛选这些任务"),
            "Single-project slot details describe serial project slots and retain missing CLI tasks");

        handler.HistorySlotDetails.Remove(third);
        Check(Read().ValueKind == JsonValueKind.Undefined, "Old monitor responses remain readable without fabricated overlap");
        var legacyAllDetails = RouterTaskPresentation.HistoryDetails(
            client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 1).GetAwaiter().GetResult(),
            allProjects: true, withoutCliCount: 2);
        Check(legacyAllDetails.ParallelProjects == "接口未提供" && !legacyAllDetails.CanFilterWithoutCli
            && !legacyAllDetails.ParallelTooltip.Contains("具体日期"),
            "Old monitors clearly report missing interface support rather than hinting at date switching");
    }

    private static JsonElement SecondActiveProject(string? elapsed) => JsonSerializer.SerializeToElement(new
    {
        projectKey = new string('e', 64),
        requestId = new string('e', 32),
        observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
        headline = "执行中", tone = "running", task = "检验场景载入流程",
        queuedCount = 41, elapsed, progressClock = "本次观察 0:14",
    });

    private static void ExpandedSummary()
    {
        using var handler = new Fixture();
        var plugin = new RouterPlugin(new RouterMonitorClient(handler));
        try
        {
            var snapshot = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            string Value(string key) => snapshot.MiniCards.Single().Summary.Single(item => item.LabelKey == key).Value.Text ?? "";
            Check(Value("router.project") == "POB" && Value("router.phase") == "清理" && Value("router.elapsed") == "1:25",
                "Expanded bar reads the public project, phase and elapsed metadata");
            handler.NativeError = true;
            snapshot = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(Value("router.phase") == "有错误" && snapshot.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.state").Status == "attention",
                "A native error observation has an attention icon even while the original operation continues");
            handler.NativeError = false;
            handler.Empty = true;
            snapshot = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(Value("router.phase") == "空闲" && Value("router.elapsed") == "", "Idle expanded cards do not retain a running duration");
            handler.Stale = true;
            snapshot = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(Value("router.phase") == "状态未确认" && Value("router.elapsed") == "", "Stale expanded data is explicitly unconfirmed");
            Check(handler.Posts == 0 && handler.Routes.All(uri => uri.AbsolutePath is "/health" or "/api/projects" or "/api/view"),
                "Expanded presentation needs no additional endpoints or execution controls");
        }
        finally { plugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }
    }

    private static void MultiProjectQueueSummary()
    {
        var first = new string('a', 64);
        var queued = Fixture.Project;
        var blocked = new string('e', 64);
        var idle = new string('f', 64);
        using var handler = new Fixture
        {
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = first, name = "P5", pending = 1, running = true },
                new { key = queued, name = "POB", pending = 9, running = false },
                new { key = blocked, name = "Manual", pending = 4, running = false },
                new { key = idle, name = "Idle", pending = 0, running = false },
            }),
        };
        JsonElement View(string key, int count, string? phase = null, bool stale = false) => JsonSerializer.SerializeToElement(new
        {
            projectKey = key, queuedCount = count, headline = "运行中", task = "synthetic",
            observedAt = DateTimeOffset.UtcNow.AddMinutes(stale ? -1 : 0).ToUnixTimeMilliseconds() / 1000d,
            currentExecution = phase is null ? null : new { phase, kind = "test" },
        });
        handler.ProjectViews[first] = View(first, 0, "running");
        handler.ProjectViews[queued] = View(queued, 9);
        handler.ProjectViews[blocked] = View(blocked, 3, "blocked");
        var plugin = new RouterPlugin(new RouterMonitorClient(handler));
        try
        {
            PluginDataSnapshot Refresh() => plugin.RefreshAsync(new(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            long? Count(PluginDataSnapshot data) => data.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.queued").Value.Integer;
            var data = Refresh();
            Check(Count(data) == 12, "An executing first project with no queue cannot hide other projects' waiting requests");
            Check(data.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.project").Value.Text == "P5"
                && data.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.state").Status == "running",
                "The global queue badge preserves the selected project's execution metadata");
            Check(handler.Routes.Count(route => route.AbsolutePath == "/api/view") == 3
                && !handler.Routes.Any(route => route.Query.Contains(idle)) && handler.Posts == 0,
                "Queue totals reuse the selected view, skip idle projects and send no controls");
            handler.ProjectViews[queued] = View(queued, 4);
            handler.ProjectViews[blocked] = View(blocked, 0, "blocked");
            Check(Count(Refresh()) == 4, "A refresh replaces the global total without retaining old counts or counting blocked work");
            handler.ProjectViews[queued] = View(queued, 0);
            Check(Count(Refresh()) == 0, "Running and blocked requests do not keep a queue badge after every queue drains");
            handler.ProjectViews[queued] = View(queued, 9, stale: true);
            Check(Refresh().Health.Code == PluginHealthCode.Unavailable, "A stale secondary project cannot produce a current aggregate");
            handler.ProjectViews[queued] = View(queued, 9);
            handler.UnavailableProject = queued;
            data = Refresh();
            Check(data.Health.Code == PluginHealthCode.Unavailable && Count(data) == 0
                && data.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.state").Status == "unknown",
                "A failed secondary project marks the aggregate unavailable instead of publishing a partial total");
            handler.UnavailableProject = null;
            handler.ProjectViews[queued] = View(first, 9);
            Check(Refresh().Health.Code == PluginHealthCode.Unavailable, "Secondary observations retain exact project binding");
            handler.Routes.Clear();
            using var client = new RouterMonitorClient(handler);
            var selected = client.SnapshotAsync(first).GetAwaiter().GetResult();
            Check(selected.ProjectKey == first && handler.Routes.Count(route => route.AbsolutePath == "/api/view") == 1,
                "Popup snapshots stay scoped to the selected project without aggregate reads");
        }
        finally { plugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }
    }

    private static void LocalQueueUnavailable()
    {
        using var handler = new Fixture { LocalQueueUnavailable = true };
        var plugin = new RouterPlugin(new RouterMonitorClient(handler));
        try
        {
            var first = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(first.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.state").Value.Text == "队列暂不可用",
                "A monitor-online local queue outage remains visible in the Router card");
            handler.LocalQueueUnavailable = false;
            plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            handler.LocalQueueUnavailable = true;
            var snapshot = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            var state = snapshot.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.state");
            Check(state.Value.Text == "队列暂不可用" && state.Status == "unknown" && snapshot.Health.Code == PluginHealthCode.Unavailable,
                "HTTP 503 local queue failures are distinct from transport disconnects");
            Check(snapshot.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.task").Value.Text!.Contains("监视进程在线"),
                "Local queue outage keeps the monitor-online explanation");
        }
        finally { plugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }
    }

    private static void TimeoutStaysVisibleAndDistinctFromDisconnect()
    {
        using var timeoutHandler = new Fixture { SimulateProjectsTimeout = true };
        var plugin = new RouterPlugin(new RouterMonitorClient(timeoutHandler));
        try
        {
            var timedOut = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            var state = timedOut.MiniCards.Single().Summary.Single(item => item.LabelKey == "router.state");
            Check(state.Value.Text == "响应超时" && state.Status == "unknown" && timedOut.Health.Code == PluginHealthCode.Unavailable,
                "First-poll timeout keeps the Router card visible with an explicit timeout status");
        }
        finally { plugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }

        using var refusedHandler = new Fixture { SimulateConnectionRefused = true };
        var unseenPlugin = new RouterPlugin(new RouterMonitorClient(refusedHandler));
        try
        {
            var refused = unseenPlugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            Check(refused.MiniCards.Count == 0 && refused.Health.Code == PluginHealthCode.Unavailable,
                "First-poll connection refused keeps the Router card hidden when no monitor has ever been observed");
        }
        finally { unseenPlugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }

        using var form = new RouterMonitorForm(new RouterMonitorClient(new Fixture()), observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.ApplyUnavailable("当前状态读取超时");
        Check(form.FreshnessText == "响应超时 · 状态未确认", "Timeout freshness banner is distinct from a transport disconnect");
        form.ApplyUnavailable("当前状态读取失败");
        Check(form.FreshnessText == "连接中断 · 状态未确认", "Non-timeout failure retains the disconnect freshness banner");
        form.Close();
    }

    private static void HistoryBuffer()
    {
        var buffer = new RouterHistoryBuffer();
        JsonElement Window(int offset, int total, int? count = null) => JsonSerializer.SerializeToElement(new
        { offset, total, items = Enumerable.Range(offset, count ?? Math.Min(100, Math.Max(0, total - offset))).Select(i => new { id = i }) });
        buffer.Store("instance/project/filter", Window(0, 206));
        Check(buffer.TryRead("instance/project/filter", 95, 5, out var slice) && slice!.Items.Count == 5
            && RouterJson.Integer(slice.Items[0], "id") == 95, "History window covers local pages through its boundary");
        Check(!buffer.TryRead("instance/project/filter", 96, 5, out _) && !buffer.TryRead("other/project/filter", 0, 5, out _)
            && !buffer.TryRead("instance/project/other-filter", 0, 5, out _), "Uncovered or differently bound history is never reused");
        buffer.Store("last", Window(200, 206));
        Check(buffer.TryRead("instance/project/filter", 95, 5, out var retainedSlice) && retainedSlice!.Items.Count == 5,
            "LRU history cache preserves recently visited filter windows across scope switches");
        Check(buffer.TryRead("last", 204, 5, out slice) && slice!.Items.Count == 2, "Partial final page is retained");
        buffer.Store("empty", Window(0, 0));
        Check(buffer.TryRead("empty", 0, 5, out slice) && slice!.Items.Count == 0, "Empty filtered history is a valid snapshot");
        for (var i = 0; i < RouterHistoryBuffer.MaxCachedKeys; i++)
            buffer.Store("lru-" + i, Window(0, 10));
        Check(!buffer.TryRead("last", 204, 5, out _), "LRU eviction bounds retained cache entries");
        Throws<InvalidDataException>(() => buffer.Store("bad", Window(0, 206, 101)));
        Throws<InvalidDataException>(() => buffer.Store("short", Window(0, 206, 5)));
        buffer.Clear(); Check(!buffer.TryRead("empty", 0, 5, out _), "History reset removes prior bindings");
    }

    private static void FinishedHistory()
    {
        var phases = new[] { "queued", "running", "settling", "blocked", "recovering", "completed", "failed", "cancelled" };
        var rows = Enumerable.Range(0, 56).Select(i => JsonSerializer.SerializeToElement(new
        {
            id = i.ToString("x32"), phase = phases[i % phases.Length],
            outcome = i % phases.Length < 5 ? "pending" : phases[i % phases.Length],
            task = "合成任务 " + i, source = "合成来源", createdLocal = "2026-11-04T10:00:00+08:00",
            executionSeconds = 3, cleanupVerified = i % phases.Length >= 5,
        })).ToArray();
        using var handler = new Fixture { HistoryItems = rows };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.SetPinned(true); form.Show(); Pump(form.RefreshViewAsync());
        var controls = AllControls(form).ToArray();
        var history = controls.OfType<System.Windows.Forms.DataGridView>().Single(grid => grid.Columns.Count == 6);
        var next = controls.OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史下一页");
        var previous = controls.OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史上一页");
        var outcome = controls.OfType<System.Windows.Forms.ComboBox>().Single(combo => combo.Items.Cast<object>().Any(item => item.ToString() == "全部结果"));
        Check(outcome.Items.Count == 4 && !outcome.Items.Cast<object>().Any(item => item.ToString() == "未结束"),
            "History offers only finished result filters");
        Check(handler.Routes.Last(uri => uri.AbsolutePath == "/api/history").Query.Contains("outcome=finished"),
            "Default history excludes unfinished requests before server pagination");
        var summary = controls.OfType<System.Windows.Forms.Label>().Single(label => label.Text == "21 条  ·  7 失败");
        Check(summary.AccessibleDescription!.Contains("成功 7 · 失败 7 · 取消 7") && !summary.AccessibleDescription.Contains("未结束"),
            "History totals and statistics describe the same finished scope");
        var ids = new List<string>(); var pages = 0;
        do
        {
            Check(history.Rows.Count > 0 && ++pages < 20, "Finished history has no empty intermediate page");
            ids.AddRange(history.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Select(row => RouterJson.Text((JsonElement)row.Tag!, "id")));
            if (!next.Enabled) break;
            next.PerformClick();
        } while (true);
        var expected = rows.Where(row => RouterJson.Text(row, "outcome") != "pending").Select(row => RouterJson.Text(row, "id"));
        Check(ids.SequenceEqual(expected) && ids.Distinct().Count() == ids.Count && previous.Enabled && !next.Enabled,
            "Finished pages cover every ended request once and stop at the actual last page");
        outcome.SelectedIndex = 2; Pump(form.HistoryAsync());
        Check(handler.Routes.Last(uri => uri.AbsolutePath == "/api/history").Query.Contains("outcome=failed")
            && history.Rows.Cast<System.Windows.Forms.DataGridViewRow>().All(row => RouterJson.Text((JsonElement)row.Tag!, "outcome") == "failed"),
            "Individual result filters retain server-side totals and rows");
        outcome.SelectedIndex = 0;
        handler.HistoryItems = rows.Where(row => RouterJson.Text(row, "outcome") == "pending").ToArray();
        Pump(form.HistoryAsync(forceRefresh: true));
        Check(history.Rows.Count == 0 && !previous.Enabled && !next.Enabled
            && controls.OfType<System.Windows.Forms.Label>().Any(label => label.Text == "0 条"),
            "An active-only queue produces empty history with zero counts and no extra pages");
        Check(handler.Posts == 0, "History filtering never controls live requests");
        form.Close();
    }

    private static void QueuePriorityRows()
    {
        using var handler = new Fixture { QueuePriorities = true };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Show();
        Pump(form.RefreshViewAsync());
        var queue = AllControls(form).OfType<System.Windows.Forms.DataGridView>().Single(grid => grid.Columns.Contains("priority"));
        Check(queue.ShowCellToolTips, "Queue task cells support hover details");
        var rows = queue.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Take(4).ToArray();
        Check(rows.Select(row => RouterJson.Integer((JsonElement)row.Tag!, "rank")).SequenceEqual([1, 2, 3, 4]),
            "Priority decoration retains the server's queue order");
        var labels = new[] { "高", "低", "普通", "—" };
        var tones = new[] { "high", "low", "normal", "missing" };
        var reasons = new[] { "解除共享编译阻塞", "可推迟的对比", "", "" };
        for (var index = 0; index < rows.Length; index++)
        {
            var row = rows[index];
            var title = RouterJson.Text((JsonElement)row.Tag!, "task");
            Check(Equals(row.Cells["task"]!.Value, title), "Queue task title stays undecorated");
            Check(Equals(row.Cells["priority"]!.Value, labels[index]), "Queue priority label");
            Check(Equals(row.Cells["priority"]!.Tag, tones[index]), "Queue priority tone");
            var tip = row.Cells["priority"]!.ToolTipText;
            Check(index >= 2 ? tip == (index == 2 ? "普通优先级" : "") : tip.Contains(labels[index]) && tip.Contains(reasons[index]),
                "Queue priority hover reason");
        }
        Pump(form.RefreshQueueAsync(userInitiated: true));
        Check(rows.SequenceEqual(queue.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Take(rows.Length)),
            "Unchanged queue observations keep the existing rows");
        handler.QueuePriorities = false;
        Pump(form.RefreshQueueAsync(userInitiated: true));
        Check(queue.Rows.Cast<System.Windows.Forms.DataGridViewRow>().All(row =>
            Equals(row.Cells["priority"]!.Value, "—")
            && row.Cells["priority"]!.ToolTipText.Length == 0
            && Equals(row.Cells["task"]!.Value, RouterJson.Text((JsonElement)row.Tag!, "task"))),
            "Queue pages with no priority data render a missing marker");
        Check(handler.Posts == 0, "Priority display never changes the queue");
        form.Close();
    }

    private static void IndependentPaneRefresh()
    {
        using var handler = new Fixture { HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously) };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Show();
        var initial = form.RefreshViewAsync();
        Check(!initial.IsCompleted, "History can remain in flight after the first current-state observation");
        handler.FailQueue = true;
        handler.Elapsed = "1:31";
        Pump(form.RefreshViewAsync());
        var labels = AllControls(form).OfType<System.Windows.Forms.Label>().ToArray();
        Check(labels.Any(label => label.Text == "用时 1:31") && form.FreshnessText.StartsWith("更新于 ")
            && labels.Any(label => label.Text == "排队 · 暂不可用"),
            "A queue failure and slow history leave the new current clock visible");
        var manual = form.RefreshViewAsync(forceHistory: true);
        Check(!manual.IsCompleted && handler.Routes.Count(uri => uri.AbsolutePath == "/api/history") == 1,
            "Manual refresh shares a matching in-flight history read");
        handler.HoldHistory.SetResult();
        Pump(Task.WhenAll(initial, manual));
        handler.HoldHistory = null;
        handler.FailQueue = false;
        var history = AllControls(form).OfType<RouterGrid>().Single(grid => grid.ColumnCount == 6);
        using var dialog = RouterMonitorForm.CreateRecordDialog((JsonElement)history.Rows[0].Tag!);
        var body = AllControls(dialog).OfType<System.Windows.Forms.RichTextBox>().Single().Text;
        Check(body.Contains("资源释放  已确认") && body.Contains("结果  测试失败")
            && !body.Contains("\"outcome\"") && AllControls(dialog).OfType<RouterButton>().Any(button => button.Text == "复制 JSON"),
            "The task detail shows a readable summary with an explicit JSON copy action");
        var previousSource = history.Rows[0].Cells[2].Value?.ToString();
        handler.FirstSource = "ultra2 · 来源刷新后标题";
        Pump(form.RefreshViewAsync(forceHistory: true));
        Check(history.Rows[0].Cells[2].Value?.ToString() == "ultra2 · 来源刷新后标题"
            && history.Rows[0].Cells[2].ToolTipText == "ultra2 · 来源刷新后标题"
            && previousSource != "ultra2 · 来源刷新后标题",
            "Refreshing history updates a row in place when only its resolved source changes");
        var provenanceRow = JsonSerializer.SerializeToElement(new
        {
            id = new string('c', 32), task = "来源标识详情测试", createdLocal = "2026-12-09T16:40:00+08:00",
            outcome = "completed", cleanupVerified = true, source = "ultra2 · 对话标题",
            sourceIdentity = new { agent = "agy", sessionId = "7cd9a965-8f02-459a-9a63-61c8fbf1d345" },
            owner = new { agent = "agy", instanceLabel = "ultra2", sessionId = "7cd9a965-8f02-459a-9a63-61c8fbf1d345" },
        });
        using var provenanceDialog = RouterMonitorForm.CreateRecordDialog(provenanceRow);
        var provenanceBody = AllControls(provenanceDialog).OfType<System.Windows.Forms.RichTextBox>().Single().Text;
        Check(provenanceBody.Contains("来源  ultra2 · 对话标题")
            && provenanceBody.Contains("来源标识  agy (ultra2) · 7cd9a965-8f02-459a-9a63-61c8fbf1d345"),
            "Record details surface structured source provenance alongside the readable source label");
        var priorHistoryHeight = history.Height;
        handler.EmptyQueue = true;
        Pump(form.RefreshViewAsync());
        Check(history.Height > priorHistoryHeight && labels.Any(label => label.Text == "排队"),
            "A confirmed empty queue releases space for history");
        form.Close();
    }

    private static void PagingReads()
    {
        using var handler = new Fixture { HistoryTotal = 206 };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.SetPinned(true); form.Show();
        using var observer = new RouterMonitorClient(new Fixture());
        form.ApplySnapshot(observer.SnapshotAsync().GetAwaiter().GetResult());
        handler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var first = form.HistoryAsync(); var shared = form.HistoryAsync();
        Check(handler.Routes.Count(uri => uri.AbsolutePath == "/api/history") == 1, "Overlapping page reads share one history request");
        handler.HoldHistory.SetResult(); Pump(Task.WhenAll(first, shared)); handler.HoldHistory = null;
        var history = AllControls(form).OfType<System.Windows.Forms.DataGridView>().Single(grid => grid.Columns.Count == 6);
        var next = AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史下一页");
        var requests = handler.Routes.Count; var initial = RouterJson.Text((JsonElement)history.Rows[0].Tag!, "id");
        for (var i = 0; i < 8; i++) next.PerformClick();
        Check(handler.Routes.Count == requests && RouterJson.Text((JsonElement)history.Rows[0].Tag!, "id") != initial,
            "Adjacent history pages render synchronously without network reads");
        handler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var obsolete = form.HistoryAsync(forceRefresh: true);
        AllControls(form).OfType<System.Windows.Forms.TextBox>().Single().Text = "latest & filter";
        var latest = form.HistoryAsync();
        handler.HoldHistory.SetResult(); Pump(Task.WhenAll(obsolete, latest)); handler.HoldHistory = null;
        Check(handler.ReadsCanceled == 1 && handler.Routes.Last().Query.Contains("latest%20%26%20filter")
            && !form.FreshnessText.Contains("中断"), "Changed filters supersede only obsolete reads without marking the Router offline");
        requests = handler.Routes.Count;
        form.ApplySnapshot(form.Snapshot! with { InstanceId = new string('b', 32) });
        Pump(form.HistoryAsync());
        Check(handler.Routes.Count == requests + 1, "Server instance changes invalidate the history window");

        Pump(form.RefreshViewAsync());
        var queue = AllControls(form).OfType<System.Windows.Forms.DataGridView>().Single(grid => grid.Columns.Contains("priority"));
        var queueNext = AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "队列下一页");
        handler.HoldHealth = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var background = form.RefreshViewAsync();
        requests = handler.Routes.Count; queueNext.PerformClick();
        Check(handler.Routes.Count == requests + 1 && handler.Routes.Last().AbsolutePath == "/api/queue"
            && RouterJson.Integer((JsonElement)queue.Rows[0].Tag!, "rank") > 1, "Queue paging does not wait for background snapshot polling");
        handler.HoldHealth.SetResult(); Pump(background); handler.HoldHealth = null;
        handler.HoldQueue = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var oldQueue = form.RefreshQueueAsync(); queueNext.PerformClick(); queueNext.PerformClick();
        var newestQueue = form.RefreshQueueAsync(userInitiated: true);
        handler.HoldQueue.SetResult(); Pump(Task.WhenAll(oldQueue, newestQueue)); handler.HoldQueue = null;
        Check(RouterJson.Integer((JsonElement)queue.Rows[0].Tag!, "rank") == 1 + queue.Rows.Count * 3,
            "Rapid queue paging keeps the newest page when older reads finish");
        Check(handler.Posts == 0, "Paging and cache work never send execution controls");
        form.Close();
    }

    private static void Pump(Task task)
    {
        var deadline = Stopwatch.StartNew();
        while (!task.IsCompleted && deadline.Elapsed < TimeSpan.FromSeconds(6))
        { System.Windows.Forms.Application.DoEvents(); Thread.Sleep(1); }
        Check(task.IsCompleted, "Synthetic read completes within its deadline"); task.GetAwaiter().GetResult();
    }

    private static void WheelPaging()
    {
        using var handler = new Fixture { HistoryTotal = 206 };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Show(); Pump(form.RefreshViewAsync());
        var grids = AllControls(form).OfType<RouterGrid>().ToArray();
        var queue = grids.Single(grid => grid.Columns.Contains("priority")); var history = grids.Single(grid => grid.Columns.Count == 6);
        string First(RouterGrid grid) => RouterJson.Text((JsonElement)grid.Rows[0].Tag!, "id");
        void Wheel(RouterGrid grid, int delta)
        {
            var args = new System.Windows.Forms.HandledMouseEventArgs(System.Windows.Forms.MouseButtons.None, 0, 10, 10, delta);
            typeof(RouterGrid).GetMethod("OnMouseWheel", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!.Invoke(grid, [args]);
            Check(args.Handled, "Wheel paging consumes the native grid wheel event");
        }
        var original = First(history); var requests = handler.Routes.Count;
        Wheel(history, 120); Wheel(history, -60);
        Check(First(history) == original && handler.Routes.Count == requests, "First-page boundary and partial wheel deltas do not read or skip a page");
        Wheel(history, -60);
        Check(First(history) == history.Rows.Count.ToString("x32") && handler.Routes.Count == requests, "High-resolution wheel deltas accumulate into one cached history page");
        Wheel(history, -240);
        Check(First(history) == (history.Rows.Count * 3).ToString("x32"), "Multi-notch wheel input preserves page distance");
        var point = form.PointToClient(history.PointToScreen(new Point(10, 10)));
        var parentWheel = new System.Windows.Forms.HandledMouseEventArgs(System.Windows.Forms.MouseButtons.None, 0, point.X, point.Y, 120);
        typeof(RouterMonitorForm).GetMethod("OnMouseWheel", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!.Invoke(form, [parentWheel]);
        Check(parentWheel.Handled && First(history) == (history.Rows.Count * 2).ToString("x32"), "Popup wheel delivery routes to the table at the event location");
        var historyPosition = First(history); Wheel(queue, -120);
        Check(RouterJson.Integer((JsonElement)queue.Rows[0].Tag!, "rank") == queue.Rows.Count + 1
            && First(history) == historyPosition && handler.Routes.Last().AbsolutePath == "/api/queue", "Queue wheel paging reads fresh data without moving history");
        Wheel(queue, -12000); var last = First(queue); requests = handler.Routes.Count; Wheel(queue, -120);
        Check(First(queue) == last && handler.Routes.Count == requests, "Last-page wheel input clamps without redundant reads");
        form.ApplyUnavailable("Synthetic disconnect"); requests = handler.Routes.Count; Wheel(history, -120); Wheel(queue, 120);
        Check(handler.Routes.Count == requests && handler.Posts == 0, "Wheel gestures neither act on unavailable data nor send controls");
        form.Close();
    }

    // Explicit opt-in: fixed loopback metadata only; no controls or production settings.
    internal static void Benchmark(string directory)
    {
        Directory.CreateDirectory(directory);
        using var handler = new ReadProbe();
        using var client = new RouterMonitorClient(handler);
        var snapshotTask = client.SnapshotAsync(); Pump(snapshotTask); var snapshot = snapshotTask.Result;
        var watch = Stopwatch.StartNew();
        var small = client.HistoryAsync(snapshot.ProjectKey, "all", "all", "all", "", 0, limit: 5); Pump(small);
        var fiveRowReadMilliseconds = watch.Elapsed.TotalMilliseconds;
        using var form = new RouterMonitorForm(client, observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.SetPinned(true); form.Show(); form.ApplySnapshot(snapshot);
        watch.Restart(); Pump(form.HistoryAsync()); var windowReadMilliseconds = watch.Elapsed.TotalMilliseconds;
        var history = AllControls(form).OfType<System.Windows.Forms.DataGridView>().Single(grid => grid.Columns.Count == 6);
        var next = AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史下一页");
        var reads = handler.HistoryReads; var samples = new List<double>();
        var pages = Math.Min(16, Math.Max(0, Math.Min(100, (int)history.Tag!) / Math.Max(1, history.Rows.Count) - 1));
        for (var i = 0; i < pages; i++)
        {
            watch.Restart(); next.PerformClick(); history.Refresh(); System.Windows.Forms.Application.DoEvents();
            samples.Add(watch.Elapsed.TotalMilliseconds);
        }
        Check(samples.Count > 0 && handler.HistoryReads == reads, "Live history pages reuse the bounded read without HTTP");
        var sorted = samples.Order().ToArray();
        File.WriteAllText(Path.Combine(directory, "router-history-performance.json"), JsonSerializer.Serialize(new
        {
            measuredAt = DateTimeOffset.UtcNow, project = snapshot.ProjectKey, retainedRecords = (int)history.Tag!,
            fiveRowReadMilliseconds, windowReadMilliseconds, cachedPages = samples.Count, cachedPageHttpReads = handler.HistoryReads - reads,
            cachedPageMedianMilliseconds = sorted[sorted.Length / 2], cachedPageP95Milliseconds = sorted[(int)Math.Ceiling(sorted.Length * .95) - 1],
            samplesMilliseconds = samples, handler.ControlRequests,
        }, new JsonSerializerOptions { WriteIndented = true }));
        Check(handler.ControlRequests == 0, "Live benchmark sends no execution controls"); form.Close();
    }

    private sealed class ReadProbe : DelegatingHandler
    {
        internal int HistoryReads, ControlRequests;
        internal ReadProbe() : base(new HttpClientHandler { AllowAutoRedirect = false, UseProxy = false }) { }
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            if (request.Method != HttpMethod.Get) { ControlRequests++; throw new InvalidOperationException("Read-only benchmark"); }
            if (request.RequestUri!.AbsolutePath == "/api/history") HistoryReads++;
            return base.SendAsync(request, cancellationToken);
        }
    }

    private static void ProjectOrdering()
    {
            var ordered = RouterMonitorForm.OrderedProjects(JsonSerializer.SerializeToElement(new[] {
                new { key = "temp", name = "A temporary", recorded = 1, pending = 20 },
                new { key = "main", name = "POB", recorded = 1000, pending = 0 },
                new { key = "tie-b", name = "B", recorded = 100, pending = 0 },
                new { key = "tie-a", name = "A", recorded = 100, pending = 0 } }));
            Check(ordered.Select(row => row.GetProperty("key").GetString()).SequenceEqual(new[] { "main", "tie-a", "tie-b", "temp" }), "Cumulative task volume ranks common projects ahead of temporary bursts, with deterministic ties");
    }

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
            Save(form, Path.Combine(directory, $"router-queue-{dpi}.png"));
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
            Save(form, Path.Combine(directory, $"router-history-{dpi}.png"));
            if (dpi == 144)
            {
                using var dialog = RouterMonitorForm.CreateRecordDialog((JsonElement)grid.Rows[0].Tag!);
                dialog.StartPosition = System.Windows.Forms.FormStartPosition.Manual;
                dialog.Location = new(-30000, -30000);
                dialog.Show();
                SaveRecordDialog(dialog, Path.Combine(directory, "router-record.png"));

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
                Save(durationForm, Path.Combine(directory, "router-durations-all-144.png"));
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
            Save(form, Path.Combine(directory, $"router-filters-{dpi}.png"));
            AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "筛选记录").PerformClick();
            form.SetPinned(false);
            Save(form, Path.Combine(directory, $"router-hover-{dpi}.png"));
            form.SetPinned(true);
            form.ApplyUnavailable("合成断线情形：保留原任务和回执，等待重新观察。");
            Check(form.FreshnessText.Contains("未确认"), "Unavailable is not idle");
            Save(form, Path.Combine(directory, $"router-unavailable-{dpi}.png"));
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
            Save(all, Path.Combine(directory, $"router-all-projects-{dpi}.png"));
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
            Save(empty, Path.Combine(directory, $"router-empty-{dpi}.png"));
            if (dpi == 144)
            {
                empty.ConfigureFor(new Rectangle(400, 900, 48, 44), true, scale, QuotaBackgroundPalette.Resolve("navy"), new Rectangle(0, 0, 1920, 1200));
                empty.PerformLayout(); Save(empty, Path.Combine(directory, "router-navy-144.png"));
            }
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
        Save(compact, Path.Combine(directory, "router-short-desktop-192.png")); compact.Close();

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
        Save(compactDurations, Path.Combine(directory, "router-compact-durations-192.png"));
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
    private static void OwnedFontScaling()
    {
        using var owner = new BarForm(new AppSettings(), QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: 192)
        { Location = new(-30000, -30000), ShowInTaskbar = false };
        owner.Show();
        using var form = new RouterMonitorForm(new RouterMonitorClient(new Fixture()), observe: false, initialProject: Fixture.Project)
        { MaximumSize = new Size(1024, 768) };
        var anchor = new Rectangle(400, 600, 48, 44);
        var scales = new[] { 2f, 2f, 1.5f, 2f, 1f, 2f };
        var fonts = new List<Font>();
        try
        {
            for (var i = 0; i < scales.Length; i++)
            {
                if (i > 0)
                {
                    // Model the font rewrite performed by native DPI handling between opens.
                    var prior = new[] { form }.Concat(AllControls(form)).Select(control => (Control: control, Font: control.Font)).ToArray();
                    foreach (var (control, font) in prior)
                    {
                        var inflated = new Font(font.FontFamily, font.Size * 2, font.Style, GraphicsUnit.Pixel);
                        fonts.Add(inflated); control.Font = inflated;
                    }
                }
                var scale = scales[i];
                form.ShowFor(owner, anchor, i % 2 == 1, scale, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette));
                Check(Math.Abs(form.Font.Size - 11 * scale) < .1, "Reopening restores the design font even at the same DPI");
                Pump(form.RefreshViewAsync());
                System.Windows.Forms.Application.DoEvents();
                var title = AllControls(form).OfType<System.Windows.Forms.Label>().Single(label => label.Text == "Boot To Base · Then Verify Scenario");
                Check(Math.Abs(title.Font.Size - 12 * scale) < .1 && title.Height >= title.Font.Height, "Current task font fits its row after DPI and pin changes");
                foreach (var grid in AllControls(form).OfType<RouterGrid>())
                {
                    Check(Math.Abs(grid.Font.Size - 11 * scale) < .1,
                        $"Grid font recovers after open {i} at scale {scale}: {grid.Font.Size} {grid.Font.Unit}");
                    // Form.SetBoundsCore caps large windows to the host desktop's track size.
                    // Whole-page fit is covered by Capture's explicit viewport cases; here verify
                    // that font drift cannot inflate the intended row height at any DPI.
                    Check(grid.Rows.Cast<System.Windows.Forms.DataGridViewRow>().All(row => row.Height == (int)Math.Round(26 * scale) && row.Height >= grid.Font.Height),
                        $"Grid rows keep their intended height after open {i} at scale {scale}: font {grid.Font.Height}, rows {string.Join(',', grid.Rows.Cast<System.Windows.Forms.DataGridViewRow>().Select(row => row.Height))}");
                }
                foreach (var button in AllControls(form).OfType<RouterButton>())
                    Check(Math.Abs(button.Font.Size - 11 * scale) < .1, "Late project chips and toolbar buttons use the same font scale");
                form.Hide();
            }
        }
        finally { foreach (var font in fonts) font.Dispose(); }
    }
    private static IEnumerable<System.Windows.Forms.Control> AllControls(System.Windows.Forms.Control parent) =>
        parent.Controls.Cast<System.Windows.Forms.Control>().SelectMany(child => new[] { child }.Concat(AllControls(child)));

    internal static MiniCardContribution Card(string status, long queued = 0) => new("card.router", RouterPlugin.Id,
        "router", ContributionKind.Metric, 0, "Router", "router.icon", "accent.router",
        [new("router.state", new("text", Text: "状态说明只在弹层出现"), status), new("router.queued", new("integer", Integer: queued)),
         new("router.project", new("text", Text: "POB")), new("router.phase", new("text", Text: status switch { "idle" => "空闲", "cleanup" => "清理", _ => "测试" })),
         new("router.elapsed", new("text", Text: status == "idle" ? "" : "1:25"))]);

    private static void PopoverInteraction()
    {
        Check(!BarForm.ShouldDismissPopover(false, true, false, false, TimeSpan.FromSeconds(1)), "Anchor/popup pointer remains visible");
        Check(!BarForm.ShouldDismissPopover(false, false, false, false, TimeSpan.FromMilliseconds(149)), "Shared hover grace period");
        Check(BarForm.ShouldDismissPopover(false, false, false, false, TimeSpan.FromMilliseconds(150)), "Hover leaves both surfaces");
        Check(!BarForm.ShouldDismissPopover(true, false, false, false, TimeSpan.FromSeconds(5)), "Pin survives pointer leave");
        Check(BarForm.ShouldDismissPopover(true, false, true, false, null), "Outside click dismisses pin");
        Check(BarForm.ShouldDismissPopover(true, true, false, true, null), "Escape dismisses pin");
        Check(TaskbarMiniLayoutMath.MinimumAreaContentWidthFor(MiniAreaIds.Router) == 112, "Expanded Router summary has enough readable content width");
        Check(TaskbarMiniLayoutMath.AreaWidth(RouterCardRenderer.Width, true, MiniAreaIds.Router) < TaskbarMiniLayoutMath.ServiceCardWidth, "Collapsed Router remains an icon module");

        var settings = new AppSettings();
        settings.PluginEnabled[MiniAreaIds.SystemMetrics] = false;
        using var bar = new BarForm(settings, QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: 96)
        { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000), ShowInTaskbar = false };
        using var popup = new RouterMonitorForm(new RouterMonitorClient(new Fixture()), observe: false, initialProject: Fixture.Project)
        { Location = new(-30000, -30000) };
        var view = new PluginMiniCardView(RouterPlugin.Id, "Router", Card("running", 3), new Dictionary<string, string>());
        bar.SetPluginMiniCards([view]);
        Check(bar.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Router).Collapsed, "New Router modules default to the compact icon");
        var compactWidth = bar.Width;
        Check(bar.SetMiniAreaFromCommand(MiniAreaIds.Router, false, null), "Existing module control expands the Router summary");
        // The glass dock keeps Router as a fixed icon slot; the expand preference is still stored.
        Check(!bar.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Router).Collapsed && bar.Width == compactWidth,
            "Router expand state is kept while the glass dock keeps its fixed Router slot");
        bar.SetMiniAreaLayouts(new Dictionary<string, MiniAreaLayout> { [MiniAreaIds.Router] = new(false, 48) });
        Check(bar.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Router) is { Collapsed: false, Width: 112 },
            "Saved expanded preference is preserved while old widths are normalized for the new content");
        bar.SetMiniAreaFromCommand(MiniAreaIds.Router, true, null);
        bar.PluginPopoverRequested += (_, request) =>
        {
            popup.SetPinned(request.Pinned);
            if (!popup.Visible) popup.Show(bar);
            request.Popup = popup;
        };
        bar.Show();
        Check(bar.OpenPluginPopover(RouterPlugin.Id), "Existing bar dispatches native popup");
        Check(popup.Pinned && popup.Visible && !popup.ShowInTaskbar, "Click pins an owned popup without a taskbar window");
        bar.SetPluginMiniCards([view with { Card = Card("cleanup", 2) }]);
        Check(popup.Visible && popup.Pinned, "Data-only refresh preserves a pinned popup");
        bar.HidePluginPopover();
        Check(!popup.Visible, "Presentation hide never sends Router controls");
    }

    private static void QueueRefreshRecovery()
    {
        using var handler = new Fixture();
        var plugin = new RouterPlugin(new RouterMonitorClient(handler));
        var root = Path.Combine(Path.GetTempPath(), "router-card-events-" + Guid.NewGuid().ToString("N"));
        var host = new ZgsTokenBarHost([plugin], new EffectiveProfile(1, "test", [],
            [new ProfilePlugin(RouterPlugin.Id, "1.0.0", true, 0, new Dictionary<string, JsonElement>())]),
            "test", root, persistProfileState: false);
        using var stop = new CancellationTokenSource(TimeSpan.FromSeconds(15));
        using var bar = new BarForm(new AppSettings(), QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true);
        bar.Show();
        Task? watching = null;
        try
        {
            host.StartAsync(stop.Token).AsTask().GetAwaiter().GetResult();
            var subscription = host.Subscribe(includeValues: true);
            void Publish(long count) => host.Publish(new(RouterPlugin.Id, DateTimeOffset.UtcNow,
                new(PluginHealthCode.Current, true, true, DateTimeOffset.UtcNow, "router.current"), [Card("running", count)], []));
            // Overflow the real bounded Host channel before the consumer starts.
            for (var i = 0; i < 100; i++) Publish(i);
            var recoveries = 0;
            watching = PluginCardEventWatcher.RunAsync(host, subscription, item =>
            {
                if (item is null) Interlocked.Increment(ref recoveries);
                bar.BeginInvoke(() => bar.SetPluginMiniCards(host.Snapshot(true).Plugins.Single().Cards!
                    .Select(card => new PluginMiniCardView(RouterPlugin.Id, "Router", card,
                        new Dictionary<string, string>(), null)).ToArray()));
                return true;
            }, stop.Token);
            void Until(Func<bool> condition)
            {
                while (!condition())
                {
                    stop.Token.ThrowIfCancellationRequested();
                    System.Windows.Forms.Application.DoEvents();
                    Thread.Sleep(1);
                }
            }
            Until(() => Volatile.Read(ref recoveries) == 1 && bar.DisplayedRouterQueuedCount == 99);
            foreach (var count in new long[] { 1, 11, 0, 3 })
            {
                Publish(count);
                Until(() => bar.DisplayedRouterQueuedCount == count);
                Check(!watching.IsCompleted, "Queue card continues refreshing after subscriber recovery");
            }
            stop.Cancel();
            Pump(watching);
            Check(watching.IsCompletedSuccessfully, "Recovered card watcher shuts down without a dangling subscription");
        }
        finally
        {
            stop.Cancel();
            if (watching is not null) Pump(watching);
            host.DisposeAsync().AsTask().GetAwaiter().GetResult();
            if (Directory.Exists(root)) Directory.Delete(root, recursive: true);
        }
    }

    private static void QueueBadgeDigits()
    {
        foreach (var dpi in new[] { 96, 144, 192 })
        {
            byte[] Render(long count)
            {
                var scale = dpi / 96f;
                using var bitmap = new Bitmap((int)(34 * scale), (int)(36 * scale));
                using var graphics = Graphics.FromImage(bitmap);
                graphics.Clear(Color.FromArgb(17, 21, 29)); graphics.ScaleTransform(scale, scale);
                using var font = new Font("Cascadia Mono", 8.5f, FontStyle.Bold, GraphicsUnit.Pixel);
                RouterCardRenderer.Draw(graphics, new RectangleF(0, 0, 34, 36), Card("running", count), font);
                using var stream = new MemoryStream(); bitmap.Save(stream, ImageFormat.Png); return stream.ToArray();
            }
            Check(!Render(10).SequenceEqual(Render(11)), $"Two-digit queue counts retain their final digit at {dpi} DPI");
            Check(Render(100).SequenceEqual(Render(101)), $"Queue badge overflow remains capped at 99+ at {dpi} DPI");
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
            Save(form, Path.Combine(directory, $"router-hover-full-{dpi}.png"));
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
        foreach (var dpi in new[] { 96, 144, 192 })
        {
            var scale = dpi / 96f;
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
            bitmap.Save(Path.Combine(directory, $"router-bar-icons-{dpi}.png"), ImageFormat.Png);
            using var expanded = new Bitmap((int)(RouterCardRenderer.Width * 3 * scale), (int)(48 * scale));
            using var expandedGraphics = Graphics.FromImage(expanded); expandedGraphics.Clear(Color.FromArgb(17, 21, 29)); expandedGraphics.ScaleTransform(scale, scale);
            using var titleFont = new Font("Microsoft YaHei UI", 10.5f, FontStyle.Bold, GraphicsUnit.Pixel);
            using var detailFont = new Font("Microsoft YaHei UI", 9, FontStyle.Regular, GraphicsUnit.Pixel);
            foreach (var (state, index) in new[] { "running", "cleanup", "idle" }.Select((state, index) => (state, index)))
                RouterCardRenderer.Draw(expandedGraphics, new RectangleF(index * RouterCardRenderer.Width, 6, RouterCardRenderer.Width, 36), Card(state, state == "idle" ? 0 : 3), font, false, titleFont, detailFont);
            expanded.Save(Path.Combine(directory, $"router-bar-expanded-{dpi}.png"), ImageFormat.Png);
        }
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
    private static void Check(bool condition, string name) { if (!condition) throw new InvalidOperationException(name); }
    private static void Throws<T>(Action action) where T : Exception
    { try { action(); } catch (T) { return; } throw new InvalidOperationException("Expected " + typeof(T).Name); }

    private sealed class Fixture : HttpMessageHandler
    {
        internal const string Project = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        internal readonly List<Uri> Routes = [];
        internal int Posts, ReadsCanceled, HistoryTotal = 76;
        internal TaskCompletionSource? HoldHistory, HoldQueue, HoldHealth;
        internal JsonElement? LastControl;
        internal JsonElement? ProjectCatalog;
        internal JsonElement[]? HistoryItems;
        internal object[]? HistoryDays;
        internal readonly Dictionary<string, JsonElement> HistorySlotDetails = new(StringComparer.Ordinal);
        internal readonly Dictionary<string, JsonElement> ProjectViews = new(StringComparer.Ordinal);
        internal string? UnavailableProject, FirstSource;
        internal string Elapsed = "1:25";
        internal bool FailQueue, FailHistory, EmptyQueue, QueuePriorities;
        internal bool AdvertiseVerifyOverview;
        internal JsonElement? VerifyOverviewPayload;
        internal bool LoseControlReply, OldApi, WrongProject, Stale, Oversized, Empty, NativeError, PreflightRefusal, LocalQueueUnavailable, SimulateProjectsTimeout, SimulateConnectionRefused;
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            Routes.Add(request.RequestUri!);
            if (SimulateConnectionRefused) throw new HttpRequestException("Synthetic connection refused");
            if (request.Method == HttpMethod.Post)
            {
                Posts++;
                Check(request.Headers.GetValues("X-Router-Control").Single() == "1", "Explicit control header");
                LastControl = JsonDocument.Parse(await request.Content!.ReadAsStringAsync(cancellationToken)).RootElement.Clone();
                if (LoseControlReply) throw new HttpRequestException("Synthetic lost reply");
                return Json(new { ok = true, requestId = new string('a', 32), notice = "取消已请求 · 等待清理", result = new { cleanupVerified = false } });
            }
            var route = request.RequestUri!.AbsolutePath;
            var gate = route switch { "/api/history" => HoldHistory, "/api/queue" => HoldQueue, "/health" => HoldHealth, _ => null };
            if (gate is not null)
            {
                try { await gate.Task.WaitAsync(cancellationToken); }
                catch (OperationCanceledException) { ReadsCanceled++; throw; }
            }
            if (route == "/health")
            {
                if (Oversized) return new(HttpStatusCode.OK) { Content = new StringContent(new string('x', 1024 * 1024 + 1)) };
                if (AdvertiseVerifyOverview)
                    return Json(new { apiVersion = OldApi ? 0 : 1, instanceId = new string('d', 32), capabilities = new[] { "verify-overview" } });
                return Json(new { apiVersion = OldApi ? 0 : 1, instanceId = new string('d', 32) });
            }
            if (route == "/api/verify/overview")
            {
                if (VerifyOverviewPayload is { } verifyPayload) return Json(verifyPayload);
                return Json(SampleVerifyOverview());
            }
            if (LocalQueueUnavailable && route is "/api/projects" or "/api/view")
                return new(HttpStatusCode.ServiceUnavailable)
                { Content = new StringContent(JsonSerializer.Serialize(new { error = route == "/api/projects" ? "Local projects unavailable" : "Local queue unavailable" }), Encoding.UTF8, "application/json") };
            if (SimulateProjectsTimeout && route == "/api/projects") throw new TaskCanceledException("Synthetic read timeout");
            if (route == "/api/projects" && ProjectCatalog is { } catalog) return Json(catalog);
            if (route == "/api/projects") return Json(new[] { new { key = Project, name = "POB", pending = 41, recorded = 1000 }, new { key = new string('a', 64), name = "Temporary_Long_Project_Name", pending = 0, recorded = 1 }, new { key = new string('f', 64), name = "POB_Manual", pending = 0, recorded = 10 }, new { key = new string('e', 64), name = "ZGSProject_5", pending = 2, recorded = 100 } });
            var selectedProject = request.RequestUri.Query.Split('&').FirstOrDefault(part => part.TrimStart('?').StartsWith("project="))?.Split('=', 2)[1] ?? Project;
            if (route == "/api/view" && selectedProject == UnavailableProject)
                return new(HttpStatusCode.ServiceUnavailable) { Content = new StringContent("{\"error\":\"Local queue unavailable\"}", Encoding.UTF8, "application/json") };
            if (route == "/api/view" && ProjectViews.TryGetValue(selectedProject, out var projectView)) return Json(projectView);
            if (route == "/api/view") return Json(new
            {
                projectKey = WrongProject ? new string('d', 64) : selectedProject,
                observedAt = DateTimeOffset.UtcNow.AddMinutes(Stale ? -1 : 0).ToUnixTimeMilliseconds() / 1000d,
                requestId = Empty ? "" : new string('a', 32), headline = Empty ? "空闲" : "清理中", task = Empty ? "—" : "POB.Tests.Runtime.DesktopAspectLockTemporaryVerification.BootToBase_ThenVerifyScenario",
                queuedCount = Empty || EmptyQueue ? 0 : 41, elapsed = Elapsed, progressClock = Empty ? "" : "距原生变化 0:08", detail = Empty ? "" : "等待原生清理证据；当前任务输入保留。", tone = Empty ? "idle" : "warning",
                currentExecution = Empty ? null : new { phase = NativeError ? "running" : "settling", kind = "test" },
                progressState = NativeError ? "native_error" : "observing",
                owner = new { label = Empty ? "" : "pro2 · 现在问题在于 · 桌面宽高比与初始化流程验证 · " + new string('长', 80) }, resourceRecovery = new { primary = new { action = "stop", label = "停止并收尾" } },
            });
            var parameters = request.RequestUri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries)
                .Select(part => part.Split('=', 2)).ToDictionary(part => part[0], part => part.Length == 2 ? part[1] : "");
            var offset = parameters.TryGetValue("offset", out var offsetText) ? int.Parse(offsetText) : 0;
            var limit = parameters.TryGetValue("limit", out var limitText) ? int.Parse(limitText) : 25;
            if (route == "/api/queue" && FailQueue)
                return new(HttpStatusCode.ServiceUnavailable) { Content = new StringContent("{\"error\":\"Local queue unavailable\"}", Encoding.UTF8, "application/json") };
            if (route == "/api/queue") return Json(new
            {
                offset, total = Empty || EmptyQueue ? 0 : 41,
                items = Enumerable.Range(offset, Empty || EmptyQueue ? 0 : Math.Min(limit, Math.Max(0, 41 - offset))).Select(i => new
                {
                    id = i.ToString("x32"), task = "合成测试 · " + i + " · " + new string('长', 28),
                    source = i == 0 && FirstSource is { } first ? first : "原对话 " + i, wait = "2:10", rank = i + 1, last = false, version = new string('b', 64),
                    queuePriority = QueuePriorities ? i switch { 0 => "high", 1 => "low", 2 => "normal", _ => null } : null,
                    queuePriorityReason = QueuePriorities ? i switch { 0 => "解除共享编译阻塞", 1 => "可推迟的对比", _ => null } : null,
                }),
            });
            if (route == "/api/history" && FailHistory)
                return new(HttpStatusCode.ServiceUnavailable) { Content = new StringContent("{\"error\":\"History unavailable\"}", Encoding.UTF8, "application/json") };
            if (route == "/api/history" && HistoryItems is { } historyItems)
            {
                var outcome = parameters.GetValueOrDefault("outcome", "all");
                if (ProjectCatalog is { } catalogWithEngines && catalogWithEngines.EnumerateArray().Any(row =>
                    RouterJson.Text(row, "key") == selectedProject && RouterJson.Text(row, "engine") == "direct-core"))
                {
                    var directRows = new[] { new { id = "9", kind = "job", mode = "compile", outcome = "completed", createdAt = 1794688800.25 } }
                        .Where(row => outcome == "all" || outcome == row.outcome).ToArray();
                    return Json(new { total = directRows.Length, offset, items = directRows });
                }
                var selected = historyItems.Where(row => outcome == "all" || RouterJson.Text(row, "outcome") == outcome
                    || outcome == "finished" && RouterJson.Text(row, "outcome") is "completed" or "failed" or "cancelled").ToArray();
                if (offset >= selected.Length) offset = Math.Max(0, (selected.Length - 1) / limit * limit);
                return Json(new
                {
                    total = selected.Length, offset, items = selected.Skip(offset).Take(limit),
                    counts = new { completed = selected.Count(row => RouterJson.Text(row, "outcome") == "completed"),
                        failed = selected.Count(row => RouterJson.Text(row, "outcome") == "failed"),
                        cancelled = selected.Count(row => RouterJson.Text(row, "outcome") == "cancelled"),
                        pending = selected.Count(row => RouterJson.Text(row, "outcome") == "pending") },
                    days = selected.Length == 0 ? Array.Empty<object>() : new object[] { new { date = "2026-11-04", total = selected.Length } },
                    groups = Array.Empty<object>(),
                });
            }
            if (route == "/api/history") return Json(new
            {
                total = HistoryTotal, offset,
                items = Enumerable.Range(offset, Math.Min(limit, Math.Max(0, HistoryTotal - offset))).Select(i => new { id = i.ToString("x32"), createdLocal = "2026-10-27T21:00:00+08:00", task = "独立测试与回执 " + i,
                    source = i == 0 && FirstSource is { } first ? first : "原对话 " + i, outcome = i % 3 == 0 ? "failed" : "completed", failureClass = PreflightRefusal && i == 0 ? "dispatch_preflight_failed" : i % 3 == 0 ? "validation_failed" : "", queueSeconds = 12.5,
                    preflightSeconds = PreflightRefusal && i == 0 ? (double?)1 : null, dispatchRecoveryWaitSeconds = PreflightRefusal && i == 0 ? (double?)2999 : null,
                    executionSeconds = 41.2, cleanupSeconds = 3.1, cleanupVerified = true }),
                counts = new { completed = 74, failed = 2, cancelled = 0, pending = 0 },
                days = HistoryDays ?? [new { date = "2026-10-27", total = 76 }],
                slotDetails = HistorySlotDetails.TryGetValue(selectedProject, out var details) ? details : (JsonElement?)null,
                groups = new[] { new { count = 76, category = "PlayMode", queueSecondsP95 = 12.5, executionSecondsP95 = 41.2, cleanupSecondsP95 = 3.1 } },
            });
            if (route == "/api/export") return new(HttpStatusCode.OK) { Content = new StringContent("id,task\noriginal-request,synthetic\n", Encoding.UTF8, "text/csv") };
            return new(HttpStatusCode.NotFound);
        }
        private static HttpResponseMessage Json<T>(T value) => new(HttpStatusCode.OK) { Content = new StringContent(JsonSerializer.Serialize(value), Encoding.UTF8, "application/json") };
    }

    private static void DailyThroughputSummary()
    {
        var daysDoc = JsonSerializer.SerializeToElement(new[]
        {
            new { date = "2026-11-22", total = 65, counts = new { completed = 54, failed = 11, cancelled = 0, pending = 0 } },
            new { date = "2026-11-21", total = 134, counts = new { completed = 120, failed = 14, cancelled = 0, pending = 0 } },
            new { date = "2026-11-20", total = 0, counts = new { completed = 0, failed = 0, cancelled = 0, pending = 0 } },
        });
        var allWindow = RouterTaskPresentation.SummarizeDailyThroughput(daysDoc.EnumerateArray(), new DateOnly(2026, 11, 22), "all");
        Check(allWindow.RangeKind == RouterHistoryRangeKind.All
            && allWindow.ActiveDays == 2 && allWindow.TotalProcessed == 199 && allWindow.TodayTotal == 65
            && allWindow.AveragePerActiveDay is > 99.4 && allWindow.AveragePerActiveDay is < 99.6
            && allWindow.SummaryText == "日均 99.5 条/天 · 活跃 2 天 · 共 199 条"
            && allWindow.TooltipSection.Contains("日均 99.5 条/天（按 2 个活跃日，共 199 条）")
            && allWindow.TooltipSection.Contains("2026-11-22  65 条（成功 54 · 失败 11）")
            && !allWindow.TooltipSection.Contains("2026-11-20"),
            "All-window throughput averages strictly across active days and omits zero-task days");

        var todayOnly = RouterTaskPresentation.SummarizeDailyThroughput(daysDoc.EnumerateArray(), new DateOnly(2026, 11, 22), "2026-11-22");
        Check(todayOnly.RangeKind == RouterHistoryRangeKind.Today
            && todayOnly.ActiveDays == 1 && todayOnly.TotalProcessed == 65 && todayOnly.TodayTotal == 65
            && todayOnly.SelectedCompleted == 54 && todayOnly.SelectedFailed == 11
            && todayOnly.SummaryText == "今日 65 条"
            && todayOnly.TooltipSection.Contains("今日（2026-11-22）· 共 65 条（成功 54 · 失败 11）"),
            "Today scope isolates only today's counts without mixing all-time totals");

        var missingToday = RouterTaskPresentation.SummarizeDailyThroughput(daysDoc.EnumerateArray(), new DateOnly(2026, 11, 23), "2026-11-23");
        Check(missingToday.RangeKind == RouterHistoryRangeKind.Today
            && missingToday.TodayTotal == 0 && missingToday.HasAnyHistory
            && missingToday.SummaryText == "今日 0 条",
            "Missing today bucket shows 今日 0 条 while retaining reference history awareness");

        var specificDay = RouterTaskPresentation.SummarizeDailyThroughput(daysDoc.EnumerateArray(), new DateOnly(2026, 11, 22), "2026-11-21");
        Check(specificDay.RangeKind == RouterHistoryRangeKind.Day
            && specificDay.RangeDate == "2026-11-21" && specificDay.TotalProcessed == 134
            && specificDay.SummaryText == "11-21 134 条",
            "Specific historical date summarizes that single day cleanly");

        var noTotals = JsonSerializer.SerializeToElement(new[] { new { date = "2026-11-22" } });
        Check(RouterTaskPresentation.SummarizeDailyThroughput(noTotals.EnumerateArray(), new DateOnly(2026, 11, 22)).SummaryText == ""
            && RouterTaskPresentation.DayOptionLabel(noTotals[0]) == "2026-11-22"
            && RouterTaskPresentation.DayOptionLabel(daysDoc[0]) == "2026-11-22 (65)",
            "Date-only day rows stay safe and formatted rows append their total");

        using var handler = TwoActiveProjects();
        using var client = new RouterMonitorClient(handler);
        var allHistory = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 25).GetAwaiter().GetResult();
        var mergedDay = RouterJson.Rows(allHistory, "days").Single(d => RouterJson.Text(d, "date") == "2026-10-27");
        Check(RouterJson.Integer(mergedDay, "total") == 152,
            "All-project history merges daily totals by date");

        handler.HistoryDays = [new { date = "2026-10-27", total = 76, counts = new { completed = 74, failed = 2, cancelled = 0, pending = 0 } }];
        var allHistoryWithCounts = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 25).GetAwaiter().GetResult();
        var mergedDayWithCounts = RouterJson.Rows(allHistoryWithCounts, "days").Single(d => RouterJson.Text(d, "date") == "2026-10-27");
        Check(RouterJson.Integer(mergedDayWithCounts, "total") == 152
            && RouterJson.Integer(RouterJson.Field(mergedDayWithCounts, "counts"), "completed") == 148
            && RouterJson.Integer(RouterJson.Field(mergedDayWithCounts, "counts"), "failed") == 4,
            "All-project history merges daily totals and outcome counts by date");

        using var form = new RouterMonitorForm(client, observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Show();
        Pump(form.RefreshViewAsync());
        Pump(form.SelectTabAsync(RouterMonitorTab.QueueAndHistory));
        var controls = AllControls(form).ToArray();
        var todayBtn = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 今日");
        var allBtn = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 全部");
        var throughputStrip = controls.OfType<RouterHistoryMetricsStrip>().Single();
        var todayKey = DateOnly.FromDateTime(DateTime.Now).ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        Check(todayBtn.Selected && !allBtn.Selected
            && handler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains($"day={todayKey}")
            && throughputStrip.Text == "今日 0 条" && throughputStrip.Visible && throughputStrip.Height > 0,
            "RouterMonitorForm defaults to Today scope with 今日 0 条 when today has no finished jobs");

        allBtn.PerformClick();
        Pump(form.HistoryAsync());
        Check(!todayBtn.Selected && allBtn.Selected
            && handler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains("day=all")
            && throughputStrip.Text == "日均 152 条/天 · 活跃 1 天 · 共 152 条"
            && throughputStrip.AccessibleDescription!.Contains("2026-10-27  152 条"),
            "Clicking 全部 switches RouterMonitorForm to all-window averages and totals");
        var dayCombo = controls.OfType<System.Windows.Forms.ComboBox>().Single(c => c.AccessibleName == "日期");
        Check(dayCombo.Items.Cast<object>().Any(item => item.ToString() == "2026-10-27 (152)"),
            "RouterMonitorForm day selector shows merged daily task totals");
        form.Close();
    }

    private static void DailyDurationBreakdown(string? captureDirectory = null)
    {
        Check(RouterTaskPresentation.FormatDuration(3.5) == "3.5s"
            && RouterTaskPresentation.FormatDuration(48) == "48s"
            && RouterTaskPresentation.FormatDuration(84) == "1m24s"
            && RouterTaskPresentation.FormatDuration(11520) == "3.2h"
            && RouterTaskPresentation.FormatSlotDuration(-1) == "0s"
            && RouterTaskPresentation.FormatSlotDuration(double.NaN) == "0s"
            && RouterTaskPresentation.FormatSlotDuration(0) == "0s"
            && RouterTaskPresentation.FormatSlotDuration(48) == "48s"
            && RouterTaskPresentation.FormatSlotDuration(3599.4) == "59m59s"
            && RouterTaskPresentation.FormatSlotDuration(3599.6) == "1h"
            && RouterTaskPresentation.FormatSlotDuration(3600) == "1h"
            && RouterTaskPresentation.FormatSlotDuration(3630) == "1h1m"
            && RouterTaskPresentation.FormatSlotDuration(5400) == "1h30m"
            && RouterTaskPresentation.FormatShare(0.3, 100) == "<1%"
            && RouterTaskPresentation.FormatShare(0, 100) == "0%"
            && RouterTaskPresentation.FormatCellDuration(41.2) == "41.2s"
            && RouterTaskPresentation.FormatCellDuration(85) == "1m25s"
            && RouterTaskPresentation.FormatCellDuration(null) == "—",
            "FormatDuration, FormatSlotDuration, FormatShare and FormatCellDuration format cleanly");

        var daysDoc = JsonSerializer.SerializeToElement(new object[]
        {
            new
            {
                date = "2026-11-22",
                total = 20,
                counts = new { completed = 18, failed = 2, cancelled = 0, pending = 0 },
                durations = new
                {
                    dispatchedCount = 20,
                    measuredCount = 15,
                    occupiedSeconds = 3600.0,
                    executionSeconds = 3000.0,
                    cleanupSeconds = 600.0,
                    readyToDispatchSeconds = 0.172,
                    readyToDispatchSamples = 2,
                    editorActiveSeconds = 1800.0,
                    routerOverheadSeconds = 720.0,
                    nonEditorScriptSeconds = 720.0,
                    unmeasuredSeconds = 360.0,
                    zeroEditorScriptCount = 3,
                },
            },
            new
            {
                date = "2026-11-21",
                total = 10,
                counts = new { completed = 10, failed = 0, cancelled = 0, pending = 0 },
                durations = new
                {
                    dispatchedCount = 10,
                    measuredCount = 10,
                    occupiedSeconds = 1800.0,
                    executionSeconds = 1500.0,
                    cleanupSeconds = 300.0,
                    editorActiveSeconds = 900.0,
                    routerOverheadSeconds = 360.0,
                    nonEditorScriptSeconds = 540.0,
                    unmeasuredSeconds = 0.0,
                    zeroEditorScriptCount = 1,
                },
            },
        });
        var summary = RouterTaskPresentation.SummarizeDailyThroughput(daysDoc.EnumerateArray(), new DateOnly(2026, 11, 22), "all");
        Check(summary.RangeKind == RouterHistoryRangeKind.All
            && summary.HasDurations && summary.TotalOccupiedSeconds == 5400.0 && summary.TotalCleanupSeconds == 900.0 && summary.DispatchedCount == 30
            && summary.AverageDailyOccupiedSeconds == 2700.0 && summary.AverageTaskOccupiedSeconds == 180.0
            && summary.ZeroEditorScriptCount == 4 && summary.MeasuredCount == 25
            && summary.SummaryText == "日均 15 条/天（45m/天）· 均占 3m · 累计 1.5h"
            && summary.TooltipSection.Contains("日均 15 条/天 · 日均占 45m · 单任务均占 3m")
            && summary.TooltipSection.Contains("从派发到释放的槽位占用共 1h30m，已拆解 25/30 条。排队和释放后处理另计。")
            && summary.TooltipSection.Contains("Editor 计时    45m (50%)")
            && summary.TooltipSection.Contains("清理确认       15m (17%)")
            && summary.TooltipSection.Contains("准备与等待     3m (3%)")
            && summary.TooltipSection.Contains("脚本其他耗时   21m (23%)")
            && summary.TooltipSection.Contains("旧未拆分历史    6m (7%)")
            && summary.TooltipSection.Contains("未观测到 Unity CLI 的脚本 4 条")
            && summary.TooltipSection.Contains("2026-11-22  20 条 · 占 1h（Editor 30m / 清理 10m / 准备 2m / 脚本其他 12m / 未拆分 6m）")
            && RouterTaskPresentation.DayOptionLabel(daysDoc[0]) == "2026-11-22 (20 · 1h)",
            "All-window throughput summarizes average task/day occupancy, cleanup-split overhead, unmeasured caveat and zero-Editor script hint");

        var todaySplit = RouterTaskPresentation.SummarizeDailyThroughput(daysDoc.EnumerateArray(), new DateOnly(2026, 11, 22), "2026-11-22");
        Check(todaySplit.RangeKind == RouterHistoryRangeKind.Today
            && todaySplit.HasDurations && todaySplit.TotalOccupiedSeconds == 3600.0 && todaySplit.TotalCleanupSeconds == 600.0 && todaySplit.DispatchedCount == 20
            && todaySplit.ZeroEditorScriptCount == 3 && todaySplit.MeasuredCount == 15
            && todaySplit.SummaryText == "今日 20 条 · 总占 1h · 均占 3m"
            && todaySplit.TooltipSection.Contains("Editor 计时    30m (50%)")
            && todaySplit.TooltipSection.Contains("清理确认       10m (17%)")
            && todaySplit.TooltipSection.Contains("准备与等待     2m (3%)")
            && todaySplit.TooltipSection.Contains("旧未拆分历史    6m (10%)")
            && todaySplit.TooltipSection.Contains("就绪到派发均值 86ms（2 条")
            && todaySplit.TooltipSection.Contains("未观测到 Unity CLI 的脚本 3 条"),
            "Today-scoped breakdown isolates today's occupied hours, cleanup share and percentages cleanly");

        var singleDayPreviewSummary = RouterTaskPresentation.SummarizeDailyThroughput(
            JsonSerializer.SerializeToElement(new[]
            {
                new
                {
                    date = "2026-11-22",
                    total = 10,
                    durations = new
                    {
                        dispatchedCount = 10, measuredCount = 10, occupiedSeconds = 7200.0,
                        executionSeconds = 6600.0, cleanupSeconds = 600.0, editorActiveSeconds = 6600.0,
                        routerOverheadSeconds = 600.0, nonEditorScriptSeconds = 0.0, unmeasuredSeconds = 0.0,
                    },
                },
            }).EnumerateArray(),
            new DateOnly(2026, 11, 22), "2026-11-22");
        Check(singleDayPreviewSummary.TooltipSection.Contains("Editor 计时    1h50m"),
            "Breakdown tooltip uses slot duration formatting for hour-scale spans");

        var todayDate = DateOnly.FromDateTime(DateTime.Now);
        var todayStr = todayDate.ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        var yesterdayStr = todayDate.AddDays(-1).ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture);
        Fixture CreateDurationFixture(bool withSlotDetails = true)
        {
            var f = TwoActiveProjects();
            if (withSlotDetails)
            {
                AddSlotDetails(f, Fixture.Project, 1_000, [0, 1_800_000], "POB 菜单整理前截图", "direct-verified-apply.py");
                AddSlotDetails(f, new string('e', 64), 1_201_000, [0, 1_800_000], "P5 测试入口", "P5 参数校验");
            }
            f.HistoryDays =
            [
                new
                {
                    date = todayStr,
                    total = 10,
                    counts = new { completed = 9, failed = 1, cancelled = 0, pending = 0 },
                    durations = new
                    {
                        dispatchedCount = 10,
                        measuredCount = 10,
                        occupiedSeconds = 1800.0,
                        executionSeconds = 1500.0,
                        cleanupSeconds = 300.0,
                        readyToDispatchSeconds = 0.086,
                        readyToDispatchSamples = 1,
                        editorActiveSeconds = 900.0,
                        routerOverheadSeconds = 300.0,
                        nonEditorScriptSeconds = 600.0,
                        unmeasuredSeconds = 0.0,
                        zeroEditorScriptCount = 2,
                    },
                },
                new
                {
                    date = yesterdayStr,
                    total = 5,
                    counts = new { completed = 5, failed = 0, cancelled = 0, pending = 0 },
                    durations = new
                    {
                        dispatchedCount = 5,
                        measuredCount = 5,
                        occupiedSeconds = 900.0,
                        executionSeconds = 750.0,
                        cleanupSeconds = 150.0,
                        editorActiveSeconds = 600.0,
                        routerOverheadSeconds = 150.0,
                        nonEditorScriptSeconds = 150.0,
                        unmeasuredSeconds = 0.0,
                        zeroEditorScriptCount = 0,
                    },
                }
            ];
            return f;
        }
        using var handler = CreateDurationFixture();
        using var client = new RouterMonitorClient(handler);
        var mergedHistory = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 25).GetAwaiter().GetResult();
        var mergedFirstItem = RouterJson.Rows(mergedHistory, "items").First();
        var mergedDay = RouterJson.Rows(mergedHistory, "days").Single(d => RouterJson.Text(d, "date") == todayStr);
        var mergedDur = RouterJson.Field(mergedDay, "durations");
        Check(RouterJson.Text(mergedFirstItem, "projectKey").Length == 64
            && RouterJson.Text(mergedFirstItem, "projectName").Length > 0
            && RouterJson.Text(mergedFirstItem, "task").Contains(" · ")
            && RouterJson.Integer(RouterJson.Field(mergedHistory, "counts"), "completed") > 0
            && RouterJson.Integer(mergedDur, "dispatchedCount") == 20
            && RouterJson.Number(mergedDur, "occupiedSeconds") == 3600.0
            && RouterJson.Number(mergedDur, "editorActiveSeconds") == 1800.0
            && RouterJson.Number(mergedDur, "nonEditorScriptSeconds") == 1200.0
            && RouterJson.Number(mergedDur, "readyToDispatchSeconds") == 0.172
            && RouterJson.Integer(mergedDur, "readyToDispatchSamples") == 2
            && RouterJson.Integer(mergedDur, "zeroEditorScriptCount") == 4
            && !RouterJson.Rows(mergedHistory, "groups").Any(),
            "All-project history merges items, project labels, counts and daily durations accurately while keeping merged groups empty");

        using var durationForm = new RouterMonitorForm(client, observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        if (captureDirectory is not null)
            durationForm.ConfigureFor(new Rectangle(400, 900, 48, 44), false, 1.5f,
                QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new Rectangle(0, 0, 1920, 1200));
        durationForm.Show();
        Pump(durationForm.RefreshViewAsync());
        Pump(durationForm.SelectTabAsync(RouterMonitorTab.QueueAndHistory));
        var durationControls = AllControls(durationForm).ToArray();
        var todayBtn = durationControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 今日");
        var allBtn = durationControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 全部");
        var durationStrip = durationControls.OfType<RouterHistoryMetricsStrip>().Single();
        Check(todayBtn.Selected && !allBtn.Selected
            && handler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains($"day={todayStr}")
            && durationStrip.Text == "今日 20 条 · 总占 1h · 均占 3m"
            && durationStrip.Visible && durationStrip.Height > 0
            && durationStrip.AccessibleDescription!.Contains("Editor 计时    30m (50%)")
            && durationStrip.AccessibleDescription!.Contains("就绪到派发均值 86ms（2 条")
            && durationStrip.Data.SlotDetails is { ParallelProjects: "POB × P5", SavedTime: "10m" }
            && durationControls.OfType<System.Windows.Forms.ComboBox>().Single(c => c.AccessibleName == "日期")
                .Items.Cast<object>().Any(item => item.ToString() == $"{todayStr} (20 · 1h)"),
            "RouterMonitorForm defaults to Today scope showing today-only occupancy and separate cleanup timing");
        if (captureDirectory is not null) Save(durationForm, Path.Combine(captureDirectory, "router-slot-occupancy.png"));
        using (var bitmap = new Bitmap(durationStrip.Width, durationStrip.Height))
            durationStrip.DrawToBitmap(bitmap, durationStrip.ClientRectangle);
        var badge = durationStrip.WarningBadgeBounds;
        Check(!badge.IsEmpty, "The missing CLI badge remains reachable with timing KPIs");
        var historyReadsBeforeHover = handler.Routes.Count;
        typeof(RouterHistoryMetricsStrip).GetMethod("OnMouseMove", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!
            .Invoke(durationStrip, [new System.Windows.Forms.MouseEventArgs(System.Windows.Forms.MouseButtons.None, 0, (int)badge.Left + 2, (int)badge.Top + 2, 0)]);
        Check(durationStrip.PointerTooltip.Contains("POB 菜单整理前截图") && durationStrip.PointerTooltip.Contains("direct-verified-apply.py")
            && handler.Routes.Count == historyReadsBeforeHover, "Hover shows the actual missing CLI tasks from the existing snapshot");

        handler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
        allBtn.PerformClick();
        System.Windows.Forms.Application.DoEvents();
        Check(!todayBtn.Selected && allBtn.Selected
            && durationStrip.Text == "日均 15 条/天（45m/天）· 均占 3m · 累计 1.5h"
            && durationControls.OfType<System.Windows.Forms.Label>().Any(l => l.Text == "正在读取…"),
            "Cold Today->All switch immediately previews metrics from cached days and shows loading summary before HTTP finishes");
        handler.HoldHistory.SetResult();
        handler.HoldHistory = null;
        Pump(durationForm.HistoryAsync());
        Check(!todayBtn.Selected && allBtn.Selected
            && handler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains("day=all")
            && durationStrip.Text == "日均 15 条/天（45m/天）· 均占 3m · 累计 1.5h"
            && durationStrip.AccessibleDescription!.Contains("Editor 计时    50m (56%)"),
            "RouterMonitorForm switches to All scope showing merged multi-day average and cumulative timing breakdown");

        durationForm.SetPinned(true);
        durationControls.OfType<RouterButton>().Single(b => b.AccessibleName == "筛选记录").PerformClick();
        Pump(durationForm.HistoryAsync());
        var dayFilter = durationControls.OfType<System.Windows.Forms.ComboBox>().Single(c => c.AccessibleName == "日期");
        dayFilter.SelectedIndex = Enumerable.Range(0, dayFilter.Items.Count).Single(i => dayFilter.Items[i]!.ToString()!.StartsWith(yesterdayStr, StringComparison.Ordinal));
        durationControls.OfType<RouterButton>().Single(b => b.Text == "筛选").PerformClick();
        Pump(durationForm.HistoryAsync());
        Check(!todayBtn.Selected && !allBtn.Selected
            && handler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains($"day={yesterdayStr}")
            && durationStrip.Text == $"{yesterdayStr[5..]} 10 条 · 总占 30m · 均占 3m",
            "Picking a historical date deselects Today/All buttons and summarizes that single day");

        var routesBeforeTodayReturn = handler.Routes.Count(u => u.AbsolutePath == "/api/history");
        todayBtn.PerformClick();
        Pump(durationForm.HistoryAsync());
        Check(todayBtn.Selected && !allBtn.Selected
            && handler.Routes.Count(u => u.AbsolutePath == "/api/history") == routesBeforeTodayReturn
            && durationStrip.Text == "今日 20 条 · 总占 1h · 均占 3m"
            && dayFilter.SelectedItem!.ToString()!.StartsWith(todayStr, StringComparison.Ordinal),
            "Clicking 今日 returns cleanly from custom historical date to Today scope using LRU cache without re-fetching");

        Pump(durationForm.SelectProjectAsync(Fixture.Project));
        var routesBeforeReturnAll = handler.Routes.Count(u => u.AbsolutePath == "/api/history");
        Pump(durationForm.SelectProjectAsync(RouterMonitorClient.AllProjects));
        Check(durationForm.Snapshot?.ProjectKey == RouterMonitorClient.AllProjects
            && handler.Routes.Count(u => u.AbsolutePath == "/api/history") == routesBeforeReturnAll
            && durationStrip.Text == "今日 20 条 · 总占 1h · 均占 3m",
            "Returning to a recently visited project reuses the LRU history cache without re-fetching");

        durationStrip.ActivateZeroEditorFilter();
        Pump(durationForm.HistoryAsync());
        Check(handler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains("category=script_no_cli")
            && durationControls.OfType<System.Windows.Forms.ComboBox>().Single(c => c.AccessibleName == "任务类型").Text == "未见 CLI",
            "Clicking the badge opens the exact missing CLI filter");

        durationForm.ApplySnapshot(durationForm.Snapshot! with { InstanceId = new string('9', 32) });
        var kindFilter = durationControls.OfType<System.Windows.Forms.ComboBox>().Single(c => c.AccessibleName == "任务类型");
        Check(kindFilter.Text == "全部类型" && !kindFilter.Items.Cast<object>().Any(item => item.ToString() == "未见 CLI"),
            "Server instance changes remove dynamic missing-CLI filter items cleanly");
        durationForm.Close();

        using var rollbackHandler = CreateDurationFixture();
        using var rollbackForm = new RouterMonitorForm(new RouterMonitorClient(rollbackHandler), observe: false)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        rollbackForm.Show();
        Pump(rollbackForm.RefreshViewAsync());
        Pump(rollbackForm.SelectTabAsync(RouterMonitorTab.QueueAndHistory));
        var rollbackControls = AllControls(rollbackForm).ToArray();
        var rollbackAllBtn = rollbackControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 全部");
        var rollbackStrip = rollbackControls.OfType<RouterHistoryMetricsStrip>().Single();
        var rollbackSummary = rollbackControls.OfType<System.Windows.Forms.Label>().Single(l => l.AccessibleDescription?.Contains("记录快照") == true);
        rollbackHandler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
        rollbackHandler.FailHistory = true;
        rollbackAllBtn.PerformClick();
        System.Windows.Forms.Application.DoEvents();
        Check(rollbackStrip.Data.SlotDetails?.ParallelProjects == "统计中",
            "All-project cold Today->All preview marks cross-project overlap as loading");
        rollbackHandler.HoldHistory.SetResult();
        rollbackHandler.HoldHistory = null;
        var rollbackDeadline = Stopwatch.StartNew();
        while (!rollbackSummary.Text.Contains("上次记录") && rollbackDeadline.Elapsed < TimeSpan.FromSeconds(6))
        {
            System.Windows.Forms.Application.DoEvents();
            Thread.Sleep(1);
        }
        Check(rollbackSummary.Text.Contains("上次记录")
            && rollbackStrip.Data.SlotDetails is { ParallelProjects: "POB × P5", SavedTime: "10m" }
            && rollbackStrip.Text == "今日 20 条 · 总占 1h · 均占 3m",
            "Failed cold Today->All read rolls back metrics strip to match the retained table rows");
        rollbackForm.Close();

        using var singleRollbackHandler = CreateDurationFixture();
        using var singleRollbackForm = new RouterMonitorForm(new RouterMonitorClient(singleRollbackHandler), observe: false, initialProject: Fixture.Project)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        singleRollbackForm.Show();
        Pump(singleRollbackForm.RefreshViewAsync());
        var singleControls = AllControls(singleRollbackForm).ToArray();
        var singleAllBtn = singleControls.OfType<RouterButton>().Single(b => b.AccessibleName == "历史范围 全部");
        var singleStrip = singleControls.OfType<RouterHistoryMetricsStrip>().Single();
        singleRollbackHandler.HoldHistory = new(TaskCreationOptions.RunContinuationsAsynchronously);
        singleAllBtn.PerformClick();
        System.Windows.Forms.Application.DoEvents();
        Check(singleStrip.Data.SlotDetails?.ParallelProjects == "单项目串行",
            "Single-project cold Today->All preview retains serial slot label without flashing loading");
        singleRollbackHandler.HoldHistory.SetResult();
        singleRollbackHandler.HoldHistory = null;
        Pump(singleRollbackForm.HistoryAsync());
        singleRollbackForm.Close();

        using var legacyHandler = CreateDurationFixture(withSlotDetails: false);
        using var legacyForm = new RouterMonitorForm(new RouterMonitorClient(legacyHandler), observe: false, initialProject: Fixture.Project)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        legacyForm.Show();
        Pump(legacyForm.RefreshViewAsync());
        var legacyStrip = AllControls(legacyForm).OfType<RouterHistoryMetricsStrip>().Single();
        legacyStrip.ActivateZeroEditorFilter();
        Pump(legacyForm.HistoryAsync());
        var legacyKind = AllControls(legacyForm).OfType<System.Windows.Forms.ComboBox>().Single(c => c.AccessibleName == "任务类型");
        Check(legacyHandler.Routes.Last(u => u.AbsolutePath == "/api/history").Query.Contains("category=script")
            && legacyKind.Text == "脚本"
            && !legacyKind.Items.Cast<object>().Any(item => item.ToString() == "未见 CLI"),
            "Old monitors fall back to script filter when clicking the missing-CLI badge");
        legacyForm.Close();

        var zeroScriptRow = JsonSerializer.SerializeToElement(new
        {
            id = new string('a', 32),
            kind = "script",
            category = "组合脚本",
            task = "pure-script.py",
            createdLocal = "2026-11-22T18:00:00+08:00",
            outcome = "completed",
            queueSeconds = 1.0,
            executionSeconds = 9.0,
            cleanupSeconds = 1.0,
            occupiedSeconds = 10.0,
            editorActiveSeconds = 0.0,
            routerOverheadSeconds = 2.0,
            nonEditorScriptSeconds = 8.0,
            unmeasuredSeconds = 0.0,
            editorCliSeconds = 0.0,
            editorCliCallCount = 0,
            cleanupVerified = true,
        });
        using var occupiedHandler = new Fixture { HistoryItems = [zeroScriptRow] };
        using var occupiedForm = new RouterMonitorForm(new RouterMonitorClient(occupiedHandler), observe: false, initialProject: Fixture.Project)
        { Opacity = 0, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        occupiedForm.Show();
        Pump(occupiedForm.RefreshViewAsync());
        var occupiedGrid = AllControls(occupiedForm).OfType<RouterGrid>().Single(g => g.ColumnCount == 6);
        Check(Equals(occupiedGrid.Rows[0].Cells[4].Value, "10s"),
            "History table duration column reports full occupiedSeconds rather than execution-only seconds when available");
        occupiedForm.Close();

        using var dialog = RouterMonitorForm.CreateRecordDialog(zeroScriptRow);
        var dialogText = AllControls(dialog).OfType<System.Windows.Forms.RichTextBox>().Single().Text;
        Check(dialogText.Contains("── 基本信息")
            && dialogText.Contains("── 阶段耗时")
            && dialogText.Contains("── 槽位时间拆解")
            && dialogText.Contains("槽位总占用 10s")
            && dialogText.Contains("时间拆分  Editor 计时 0s · 清理确认 1s · 准备与等待 1s · 脚本其他耗时 8s")
            && dialogText.Contains("Unity CLI 调用 0 次（0s）")
            && dialogText.Contains("本次未观测到 Unity CLI 进程"),
            "Record dialog displays structured sections, distinct cleanup timing and a zero-CLI observation");
    }

    private static void AllProjectPagesSkipIdleQueuesAndEmptyHistory()
    {
        using var handler = new Fixture();
        var handoff = new string('b', 64);
        var archivedOnly = new string('9', 64);
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(
            Enumerable.Range(1, 31).Select(index => new
            {
                key = index.ToString("x64"), name = $"Idle {index}", mode = "direct",
                pending = 0, running = false, recorded = 0, legacyTasks = 0,
            })
            .Append(new { key = Fixture.Project, name = "POB", mode = "direct", pending = 41, running = true, recorded = 1000, legacyTasks = 0 })
            .Append(new { key = archivedOnly, name = "Archived", mode = "direct", pending = 0, running = false, recorded = 10, legacyTasks = 0 })
            .Append(new { key = handoff, name = "Handoff", mode = "handoff", pending = 0, running = false, recorded = 0, legacyTasks = 1 }));
        handler.ProjectViews[handoff] = JsonSerializer.SerializeToElement(new
        {
            projectKey = handoff, observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            requestId = "", queuedCount = 0, tone = "warning",
        });
        using var client = new RouterMonitorClient(handler);
        _ = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        handler.Routes.Clear();

        var queue = client.QueueAsync(RouterMonitorClient.AllProjects, 0, limit: 20).GetAwaiter().GetResult();
        var queueRoutes = handler.Routes.Where(uri => uri.AbsolutePath == "/api/queue").Select(uri => uri.Query).ToArray();
        Check(queueRoutes.Length == 2
            && queueRoutes.Any(q => q.Contains("project=" + Fixture.Project))
            && queueRoutes.Any(q => q.Contains("project=" + handoff))
            && RouterJson.Integer(queue, "total") == 82,
            "All-project queue skips 32 confirmed idle direct projects");

        handler.Routes.Clear();
        _ = client.HistoryAsync(RouterMonitorClient.AllProjects, "all", "finished", "all", "", 0, limit: 25).GetAwaiter().GetResult();
        var historyRoutes = handler.Routes.Where(uri => uri.AbsolutePath == "/api/history").Select(uri => uri.Query).ToArray();
        Check(historyRoutes.Length == 2
            && historyRoutes.Any(q => q.Contains("project=" + Fixture.Project))
            && historyRoutes.Any(q => q.Contains("project=" + archivedOnly)),
            "All-project history skips projects with zero recorded and zero pending jobs");

        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new[]
        {
            new { key = 1.ToString("x64"), name = "Idle 1", mode = "direct", pending = 0, running = false, recorded = 0, legacyTasks = 0 },
        });
        _ = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        handler.Routes.Clear();
        var emptyQueue = client.QueueAsync(RouterMonitorClient.AllProjects, 0, limit: 20).GetAwaiter().GetResult();
        Check(handler.Routes.Count == 0 && RouterJson.Integer(emptyQueue, "total") == 0 && !RouterJson.Rows(emptyQueue, "items").Any(),
            "All-idle direct catalog returns an empty global queue with zero HTTP fan-out");
    }

    private static void HiddenWarmUpSkipsRepeatedHistoryLoops()
    {
        using var handler = new Fixture { EmptyQueue = true };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        Pump(form.WarmInBackgroundAsync());
        var initialHistoryReads = handler.Routes.Count(uri => uri.AbsolutePath == "/api/history");
        var initialQueueReads = handler.Routes.Count(uri => uri.AbsolutePath == "/api/queue");
        Check(initialHistoryReads == 1 && initialQueueReads == 1 && !form.Visible,
            "First hidden warm-up populates snapshot, queue, and initial history once");

        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new[]
        {
            new { key = Fixture.Project, name = "POB", mode = "direct", pending = 0, running = false, recorded = 1001, legacyTasks = 0 },
        });
        Pump(form.RefreshViewAsync(backgroundWarm: true));
        Check(handler.Routes.Count(uri => uri.AbsolutePath == "/api/history") == initialHistoryReads
            && handler.Routes.Count(uri => uri.AbsolutePath == "/api/queue") == initialQueueReads,
            "Subsequent hidden warm-ups keep snapshot fresh without repeating idle queue or history loops");

        form.Show();
        Pump(form.RefreshViewAsync());
        Check(handler.Routes.Count(uri => uri.AbsolutePath == "/api/history") == initialHistoryReads + 1,
            "Opening the panel immediately refreshes history when the recorded signature changed");
        form.Close();
    }

    private static void WarmAllProjectsHistoryOpensAndPages()
    {
        var rows = Enumerable.Range(0, 76).Select(i => JsonSerializer.SerializeToElement(new {
            id = i.ToString("x32"), task = "Task " + i, outcome = "completed",
            createdAt = 100000 - i, occupiedSeconds = 12, editorActiveSeconds = 4.79,
        })).ToArray();
        using var handler = new Fixture
        {
            EmptyQueue = true, HistoryItems = rows,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[] {
                new { key = Fixture.Project, name = "POB", mode = "scheduler",
                      pending = 0, running = false, recorded = rows.Length, legacyTasks = 0 },
            }),
        };
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler))
            { StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.Prewarm(1, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette));
        Pump(form.WarmInBackgroundAsync());
        var first = handler.Routes.Single(uri => uri.AbsolutePath == "/api/history");
        var limit = int.Parse(System.Web.HttpUtility.ParseQueryString(first.Query)["limit"]!);
        var history = AllControls(form).OfType<System.Windows.Forms.DataGridView>().Single(grid => grid.Columns.Count == 6);
        Check(limit >= 2 * history.RowCount && limit < RouterHistoryBuffer.Capacity && history.RowCount > 0,
            "A hidden all-project window warms the viewport and the next page without fetching 100 rows per project");
        Pump(form.SelectTabAsync(RouterMonitorTab.QueueAndHistory));
        var reads = handler.Routes.Count;
        var firstPaintReads = -1;
        history.Paint += (_, _) =>
        {
            if (firstPaintReads < 0 && history.Visible && history.RowCount > 0) firstPaintReads = handler.Routes.Count;
        };
        form.Show();
        form.Refresh();
        using (var frame = new Bitmap(history.Width, history.Height))
            history.DrawToBitmap(frame, history.ClientRectangle);
        System.Windows.Forms.Application.DoEvents();
        Check(firstPaintReads == reads, $"The cached populated grid paints before opening reads ({reads}, {firstPaintReads})");

        form.SetPinned(true);
        var next = AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史下一页");
        var ids = new List<string>();
        for (var page = 0; page < rows.Length; page++)
        {
            foreach (System.Windows.Forms.DataGridViewRow row in history.Rows)
            {
                var item = (JsonElement)row.Tag!;
                Check(RouterJson.Number(item, "editorActiveSeconds") == 4.79, "Warm and later history pages retain measured time");
                ids.Add(RouterJson.Text(item, "id"));
            }
            if (!next.Enabled) break;
            next.PerformClick();
            System.Windows.Forms.Application.DoEvents();
        }
        Check(ids.SequenceEqual(rows.Select(row => RouterJson.Text(row, "id"))) && !next.Enabled,
            "Paging across the edge of the smaller warm window preserves every ID, order and final boundary");
        var previous = AllControls(form).OfType<System.Windows.Forms.Button>().Single(button => button.AccessibleName == "历史上一页");
        for (var i = 0; i < rows.Length && previous.Enabled; i++) previous.PerformClick();
        Check(!previous.Enabled, "Fixture returned to the first page before hiding");
        form.Hide(); form.SetPinned(false);
        var incoming = JsonSerializer.SerializeToElement(new { id = "newest", task = "New task", outcome = "completed", createdAt = 100001 });
        handler.HistoryItems = [incoming, .. rows];
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new[] {
            new { key = Fixture.Project, name = "POB", mode = "scheduler", pending = 0,
                  running = false, recorded = rows.Length + 1, legacyTasks = 0 },
        });
        Pump(form.RefreshViewAsync(backgroundWarm: true));
        form.Show(); form.Refresh();
        using (var frame = new Bitmap(form.Width, form.Height))
            form.DrawToBitmap(frame, form.ClientRectangle);
        var opened = new TaskCompletionSource();
        form.BeginInvoke(() => opened.SetResult());
        Pump(opened.Task);
        Check(RouterJson.Text((JsonElement)history.Rows[0].Tag!, "id") == "newest",
            "A changed hidden history is refreshed on opening without waiting for the next timer poll");
        form.Close();
    }

    private static void EditorWindowVisibilityAcrossBarAndPanel()
    {
        var idleKey = 1.ToString("x64");
        using var handler = new Fixture
        {
            ProjectCatalog = JsonSerializer.SerializeToElement(new[]
            {
                new { key = idleKey, name = "Idle", mode = "direct", pending = 0, running = false, recorded = 10, legacyTasks = 0, windowPhase = (string?)null },
                new { key = Fixture.Project, name = "POB", mode = "direct", pending = 0, running = false, recorded = 1000, legacyTasks = 0, windowPhase = (string?)"running" },
            }),
        };
        JsonElement WindowView(string phase, string headline, string tone, string error = "") => JsonSerializer.SerializeToElement(new
        {
            projectKey = Fixture.Project,
            observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            requestId = "",
            headline,
            tone,
            progressState = phase == "blocked" ? "window_blocked" : "window_running",
            task = "ZOS-1206 复现",
            elapsed = "1:45",
            detail = phase == "blocked" ? "外部窗口未释放，后续派发已暂停" : "外部窗口占用中，后续队列自动等待",
            error,
            queuedCount = 0,
            currentExecution = (object?)null,
            owner = new { label = "pro2 · ZOS-1206 复现" },
            editorWindow = new
            {
                id = new string('f', 32),
                phase,
                admissionPaused = true,
                manualPause = false,
                reason = "ZOS-1206 复现",
                error = string.IsNullOrEmpty(error) ? null : error,
            },
        });
        handler.ProjectViews[Fixture.Project] = WindowView("running", "外部窗口运行中", "warning");

        var plugin = new RouterPlugin(new RouterMonitorClient(handler));
        try
        {
            var running = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            var runningSummary = running.MiniCards.Single().Summary.ToDictionary(item => item.LabelKey);
            Check(running.Health.Code == PluginHealthCode.Current
                && runningSummary["router.project"].Value.Text == "POB"
                && runningSummary["router.state"].Status == "running"
                && runningSummary["router.phase"].Value.Text == "外部窗口"
                && runningSummary["router.elapsed"].Value.Text == "1:45",
                "Taskbar card selects and displays an active external window even with zero pending jobs");

            handler.ProjectViews[Fixture.Project] = WindowView("blocked", "外部窗口待处理", "negative", "Packages/manifest.json 未恢复");
            var blocked = plugin.RefreshAsync(new PluginRefreshContext(DateTimeOffset.UtcNow, "test", 0), default).AsTask().GetAwaiter().GetResult();
            var blockedSummary = blocked.MiniCards.Single().Summary.ToDictionary(item => item.LabelKey);
            Check(blockedSummary["router.state"].Status == "attention"
                && blockedSummary["router.phase"].Value.Text == "窗口待处理",
                "Blocked external window surfaces attention icon and status on the taskbar card");
        }
        finally { plugin.DisposeAsync().AsTask().GetAwaiter().GetResult(); }

        using var client = new RouterMonitorClient(handler);
        var all = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Check(all.ActiveProjects.Count == 1
            && all.ActiveProjects[0].Name == "POB"
            && RouterJson.Text(all.View, "tone") == "negative"
            && RouterJson.Text(all.View, "headline") == "外部窗口待处理",
            "All-project overview surfaces active or blocked external windows without needing a job requestId");

        // Mixed 1 active job + 1 active external-window-only project distinguishes jobCount from windowCount.
        var savedCatalog = handler.ProjectCatalog;
        handler.ProjectCatalog = JsonSerializer.SerializeToElement(new[]
        {
            new { key = Fixture.Project, name = "POB", mode = "direct", pending = 0, running = false, recorded = 1000, legacyTasks = 0, windowPhase = (string?)"running" },
            new { key = idleKey, name = "Other", mode = "direct", pending = 1, running = true, recorded = 10, legacyTasks = 0, windowPhase = (string?)null },
        });
        handler.ProjectViews[idleKey] = JsonSerializer.SerializeToElement(new
        {
            projectKey = idleKey,
            observedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
            requestId = new string('a', 32),
            queuedCount = 0,
            headline = "运行中",
            tone = "running",
        });
        var mixedAll = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        Check(mixedAll.ActiveProjects.Count == 2
            && RouterJson.Text(mixedAll.View, "headline") == "1 个任务 · 1 个窗口",
            "All-project overview separates running job count from external-window-only projects.");
        handler.ProjectCatalog = savedCatalog;
        handler.ProjectViews.Remove(idleKey);

        using var form = new RouterMonitorForm(client, observe: false, initialProject: Fixture.Project)
        { ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        form.SetPinned(true);
        form.Show();
        Pump(form.RefreshViewAsync());
        var labels = AllControls(form).OfType<System.Windows.Forms.Label>().ToArray();
        var currentMenu = AllControls(form).OfType<RouterButton>().Single(b => b.AccessibleName == "当前任务操作");
        Check(labels.Any(l => l.Visible && l.Text == "ZOS-1206 复现")
            && labels.Any(l => l.Visible && l.Text == "用时 1:45")
            && !currentMenu.Enabled,
            "Single-project view displays external window reason and elapsed clock without enabling job controls");
        form.Close();
    }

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
            Check(!board.Model.Available && board.ExpandedSlotId is null && board.DesiredLogicalHeight < 80,
                $"Unavailable state resets Verify Board to compact offline indicator cleanly (scale={scale})");
            form.Close();
        }
    }

    private static void CaptureVerifyPool(string directory)
    {
        var slot01Key = new string('1', 64);
        var slot02Key = new string('e', 64);
        using var handler = new Fixture
        {
            AdvertiseVerifyOverview = true,
            QueuePriorities = true,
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
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        {
            ShowInTaskbar = false,
            StartPosition = System.Windows.Forms.FormStartPosition.Manual,
            Location = new(-30000, -30000),
        };
        const float scale = 1.5f;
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
        Save(form, Path.Combine(directory, "router-queue-history-144.png"));
        form.Close();
    }
}
