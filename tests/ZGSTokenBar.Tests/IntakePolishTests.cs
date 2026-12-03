using System.Drawing;
using System.Reflection;
using System.Text.Json;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

internal static class IntakePolishTests
{
    private const string First = "08e86d2a-3133-4473-8084-f7048c6bf128";
    private const string Second = "63ff7bd0-9985-46a2-a320-fe85f2dcd08c";
    private const string Access = """{"subject":"fixture","authorization_revision":"r1","projects":[{"project_key":"LAB","title":"Lab"}],"project_access":[{"project_key":"LAB","capabilities":["work_item.read"]}]}""";

    internal static void Run(string? captures = null)
    {
        var context = SynchronizationContext.Current;
        try { QueryScopes(); Overview(); TriageHistory(captures); EmptyStates(captures); NoReadableProjects(); ContextChangeClearsRows(); SequentialSelection(); }
        finally { SynchronizationContext.SetSynchronizationContext(context); }
    }

    private static void QueryScopes()
    {
        var reads = new List<string[]>();
        var client = new IntakeObserverClient((args, _) => { reads.Add(args.ToArray()); return Task.FromResult(Json("""{"items":[]} """)); });
        var access = new IntakeAccess("fixture", "r1", null, [new("LAB", "Lab"), new("SYS", "Sys")]);
        foreach (var view in new[] { IntakeItemsView.Recent, IntakeItemsView.Triage, IntakeItemsView.Pending, IntakeItemsView.Running })
        {
            reads.Clear(); client.ItemsAsync(access, null, view, true, default).GetAwaiter().GetResult();
            Check(reads.Count == 2 && reads.All(a => a[0] == "list" && a[1] == "--project-key" && a.Contains("--limit")
                && a.Contains("--blocked") && !a.Contains("--all")), "Every queue query stays bounded and scoped to readable projects.");
            Check(reads.All(a => view switch {
                IntakeItemsView.Triage => a.Contains("--status") && a.Contains("pending_triage"),
                IntakeItemsView.Pending => a.Contains("--execution") && a.Contains("pending"),
                IntakeItemsView.Running => a.Contains("--execution") && a.Contains("running"),
                _ => !a.Contains("--execution") && !a.Contains("--status") }), "Queue filtering is performed by the authoritative endpoint, not a capped recent list.");
        }
        var denied = false; var before = reads.Count;
        try { client.ItemsAsync(access, "OUTSIDE", IntakeItemsView.Recent, false, default).GetAwaiter().GetResult(); }
        catch (IntakeReadException error) when (error.Code == "denied") { denied = true; }
        Check(denied && reads.Count == before, "A project outside read access is rejected before invoking the CLI.");
        var invalid = new IntakeObserverClient((_, _) => Task.FromResult(Json("{}")));
        var rejected = false;
        try { invalid.RecentAsync("LAB", false, default).GetAwaiter().GetResult(); }
        catch (IntakeReadException error) when (error.Code == "invalid") { rejected = true; }
        Check(rejected, "Missing list data cannot become a successful empty queue.");
    }

    private static void Overview()
    {
        var reads = new List<string>();
        var revision = "r1";
        var client = new IntakeObserverClient((args, _) =>
        {
            reads.Add(args[0]);
            if (args[0] == "whoami") return Task.FromResult(Json(Access));
            Check(args is ["api", "GET", "/work-items/intake-overview", "--query", "limit=16"], "The default overview is a single bounded Gateway query.");
            return Task.FromResult(Json($$"""
                {"schema_version":1,"observed_at_ms":1794688800000,"authorization_revision":"{{revision}}",
                 "counts":{"processing_count":8,"pending_triage":1,"queued_execution":0,"running_execution":0,"blocked":1,"pending_acceptance":2},
                 "active_items":[{"work_item_id":"{{First}}","work_item_number":"ZOS-1","project_key":"LAB","status":"rework","phase":"running","blocked":true}],
                 "nodes":[{"freshness":"live","dispatch_ready":true},{"freshness":"stale","dispatch_ready":true}]}
                """));
        });
        using var form = new IntakeObserverForm(true, client, observeOnShow: false);
        Wait(form.LoadRecentAsync());
        var grid = Children(form).OfType<RouterGrid>().Single(g => g.Columns.Count == 4);
        Check(reads.SequenceEqual(new[] { "whoami", "api" }) && form.Observation is { Recent: 1, ItemLoaded: false }
            && grid.Rows[0].Tag is IntakeItem { Phase: "running", Blocked: true }
            && Children(form).OfType<Label>().Any(label => label.Text == "处理中 8 · 节点就绪 1/2"),
            "The overview uses server totals and fresh node readiness without requesting individual items.");
        revision = "changed"; Wait(form.RefreshVisibleAsync());
        Check(form.Observation is { Recent: 0, ItemLoaded: false } && !Children(form).OfType<Label>().Any(label => label.Text.Contains("节点就绪")),
            "A changed authorization revision clears the previous items and node observation.");
    }

    private static void TriageHistory(string? captures)
    {
        var revision = "r1";
        var access = Access;
        var whoamiReads = 0;
        var reads = new List<string>();
        var client = new IntakeObserverClient((args, _) =>
        {
            if (args[0] == "whoami")
            {
                whoamiReads++;
                if (access.Length == 0) throw new IntakeReadException("signed_out");
                return Task.FromResult(Json(access));
            }
            if (args[0] == "get")
                return Task.FromResult(Json($$$"""{"item":{"work_item_id":"{{{First}}}","work_item_number":"ZOS-1","project_key":"LAB","status":"pending_triage"}}"""));
            if (args[0] == "history")
                return Task.FromResult(Json("""
                    {"transitions":[
                      {"created_at":"2026-12-01T12:00:00Z","command":"record_precheck_no_issue","to_status":"pending_triage"},
                      {"created_at":"2026-11-01T12:00:00Z","command":"record_precheck_no_issue","to_status":"screened_no_issue"}]}
                    """));
            Check(args is ["api", "GET", "/work-items", "--query", "limit=24", "--query", _, "--query", "sort=updated_desc"],
                "Triage history uses a bounded item page.");
            reads.Add(args[6]);
            return Task.FromResult(args[6] switch
            {
                "offset=0" => Json($$$"""
                    {"authorization_revision":"{{{revision}}}","next_offset":24,"items":[
                     {"work_item_id":"{{{First}}}","work_item_number":"ZOS-1","project_key":"LAB","status":"pending_execution",
                      "triage":{"decision":"auto_execute","summary":"Confirmed reproduction"}},
                     {"work_item_id":"{{{Second}}}","work_item_number":"ZOS-2","project_key":"LAB","status":"passed"},
                     {"work_item_id":"00000000-0000-4000-8000-000000000003","project_key":"OTHER","triage_note":"Outside scope"}]}
                    """),
                "offset=24" => Json("""
                    {"authorization_revision":"r1","next_offset":48,"items":[
                     {"work_item_id":"00000000-0000-4000-8000-000000000004","project_key":"LAB","status":"passed"}]}
                    """),
                "offset=48" => Json($$"""
                    {"authorization_revision":"r1","next_offset":null,"items":[
                     {"work_item_id":"{{Second}}","work_item_number":"ZOS-2","project_key":"LAB","status":"screened_no_issue"},
                     {"work_item_id":"00000000-0000-4000-8000-000000000005","project_key":"LAB","triage_note":"Original recorded note"}]}
                    """),
                _ => throw new InvalidOperationException("Unexpected history offset."),
            });
        });
        using var form = new IntakeObserverForm(true, client, observeOnShow: false) { Opacity = 0 };
        form.ConfigureFor(new(-29400, -27800, 52, 52), true, 1,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new(-30000, -30000, 3840, 2160));
        form.Show();
        Wait(form.SetItemsViewAsync(IntakeItemsView.History));
        var grid = Children(form).OfType<RouterGrid>().Single(g => g.Columns.Count == 4);
        var older = Children(form).OfType<RouterButton>().Single(b => b.Text == "更早");
        var newer = Children(form).OfType<RouterButton>().Single(b => b.Text == "较新");
        Check(form.TriageRecordCount == 1 && Equals(grid.Rows[0].Cells[2].Value, "决定自动执行")
            && grid.Rows[0].Cells[2].ToolTipText == "Confirmed reproduction" && older.Enabled && !newer.Enabled,
            "An active item with a real decision appears, while a closed item without a decision and items outside the current scope do not.");
        older.PerformClick();
        Check(form.TriageRecordCount == 0 && older.Enabled && newer.Enabled && grid.EmptyDetail.Contains("更早"),
            "An empty candidate page can advance to earlier records.");
        older.PerformClick();
        Check(form.TriageRecordCount == 2 && Equals(grid.Rows[0].Cells[2].Value, "预检已归档")
            && Equals(grid.Rows[1].Cells[2].Value, "原卡有记录") && !older.Enabled && newer.Enabled,
            "Legacy prechecks and notes remain visible and terminal pagination settles.");
        if (captures is not null)
        {
            Directory.CreateDirectory(captures);
            foreach (var scale in new[] { 1f, 1.5f, 2f })
            {
                form.ConfigureFor(new(-29400, -27800, 52, 52), true, scale,
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new(-30000, -30000, 3840, 2160));
                form.PerformLayout(); Application.DoEvents();
                Check(older.Parent!.ClientRectangle.Contains(older.Bounds) && newer.Parent!.ClientRectangle.Contains(newer.Bounds),
                    "History paging controls fit their footer at each DPI.");
                using var image = new Bitmap(form.Width, form.Height);
                form.DrawToBitmap(image, new Rectangle(Point.Empty, image.Size));
                image.Save(Path.Combine(captures, $"intake-triage-history-{(int)(96 * scale)}dpi.png"));
            }
        }
        newer.PerformClick(); newer.PerformClick();
        Check(reads.SequenceEqual(new[] { "offset=0", "offset=24", "offset=48", "offset=24", "offset=0" }),
            "The history controls read exactly one page per action.");
        Wait(form.LoadItemAsync(First));
        var timeline = Children(form).OfType<RouterGrid>().Single(g => g.Columns.Count == 3);
        Check(Equals(timeline.Rows[1].Cells[1].Value, "预检待复核") && Equals(timeline.Rows[1].Cells[2].Value, "待分拣")
            && Equals(timeline.Rows[2].Cells[1].Value, "预检归档") && Equals(timeline.Rows[2].Cells[2].Value, "历史归档"),
            "The same precheck command must follow the transition status for current and legacy records.");

        var previousReadCount = reads.Count;
        var previousWhoamiCount = whoamiReads;
        Wait(form.RefreshObservationAsync());
        Check(whoamiReads == previousWhoamiCount + 1 && reads.Count == previousReadCount && older.Enabled
            && form.Observation is { Recent: 1, Timeline: 3, ItemLoaded: true },
            "A periodic history check verifies access without reloading the page or losing the selected item.");
        access = Access.Replace("\"r1\"", "\"r2\"", StringComparison.Ordinal);
        Wait(form.RefreshObservationAsync());
        Check(reads.Count == previousReadCount && form.Observation is { Recent: 0, Timeline: 0, ItemLoaded: false }
            && form.Observation.Status.Contains("权限已变化") && !older.Enabled && !newer.Enabled,
            "A changed session clears the history page, selected timeline, and paging state on the next timer check.");

        access = Access;
        Wait(form.LoadRecentAsync());
        access = "";
        Wait(form.RefreshObservationAsync());
        Check(form.TriageRecordCount == 0 && form.Observation.Projects == 0 && form.Observation.Status.Contains("登录"),
            "Signing out clears already-displayed history on the next timer check.");

        access = Access;
        Wait(form.LoadRecentAsync());
        access = Access.Insert(1, "\"expires_at\":\"2000-01-01T00:00:00Z\",");
        Wait(form.RefreshObservationAsync());
        Check(form.TriageRecordCount == 0 && form.Observation.Projects == 0 && form.Observation.Status.Contains("登录"),
            "An expired authorization cannot keep the history page visible.");

        access = Access;
        revision = "r2"; Wait(form.RefreshVisibleAsync());
        Check(form.TriageRecordCount == 0 && form.Observation.Status.Contains("权限已变化"),
            "A history response from another authorization revision clears the rows before display.");
    }

    private static void EmptyStates(string? captures)
    {
        var waiting = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        var fail = false;
        var client = new IntakeObserverClient((args, _) => args[0] == "whoami" ? Task.FromResult(Json(Access))
            : fail ? Task.FromException<JsonElement>(new IntakeReadException("unavailable")) : waiting.Task);
        using var form = new IntakeObserverForm(true, client, observeOnShow: false) { Opacity = 0 };
        var grids = Children(form).OfType<RouterGrid>().ToArray();
        var recent = grids.Single(g => g.Columns.Count == 4); var history = grids.Single(g => g.Columns.Count == 3);
        Check(history.EmptyTitle == "尚未选择工单" && !history.EmptyDetail.Contains("新的任务"), "An unselected history is not presented as an empty execution queue.");
        var operation = form.SetItemsViewAsync(IntakeItemsView.Recent);
        Check(recent.EmptyTitle.Contains("读取") && form.Observation.Status.Contains("读取"), "Pending data is explicitly loading, not an empty queue.");
        Capture("loading");
        waiting.SetResult(Json("""{"items":[]} """)); Wait(operation);
        Check(recent.EmptyTitle == "没有匹配的近期工单", "A successful empty recent view has its own state.");
        Wait(form.SetItemsViewAsync(IntakeItemsView.Pending));
        Check(recent.EmptyTitle == "当前没有待执行工单", "The pending queue's empty message matches its selected source.");
        Capture("empty-pending");
        fail = true; Wait(form.RefreshVisibleAsync());
        Check(recent.EmptyTitle == "工单暂不可用" && form.Observation.Status.Contains("暂不可用"), "An unavailable source cannot be rendered as a successful empty queue.");
        Capture("unavailable");

        void Capture(string name)
        {
            if (captures is null) return;
            Directory.CreateDirectory(captures);
            foreach (var scale in new[] { 1f, 1.5f, 2f })
            {
                form.ConfigureFor(new(-29400, -27800, 52, 52), false, scale,
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), new(-30000, -30000, 3840, 2160));
                if (!form.Visible) form.Show();
                form.PerformLayout(); Application.DoEvents();
                foreach (var control in Children(form).Where(c => c.Visible && c is RouterButton or CheckBox))
                    if (control.Parent is FlowLayoutPanel flow)
                        Check(flow.ClientRectangle.Contains(control.Bounds), "Monitor toolbar controls must fit their row at each DPI.");
                using var bitmap = new Bitmap(form.Width, form.Height);
                form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                bitmap.Save(Path.Combine(captures, $"intake-{name}-{(int)(96 * scale)}dpi.png"));
            }
        }
    }

    private static void NoReadableProjects()
    {
        var reads = new List<string>();
        var client = new IntakeObserverClient((args, _) =>
        {
            reads.Add(args[0]);
            return Task.FromResult(Json("""{"subject":"fixture","authorization_revision":"r1","projects":[],"project_access":[]}"""));
        });
        using var form = new IntakeObserverForm(true, client, observeOnShow: false);
        Wait(form.LoadRecentAsync());
        var recent = Children(form).OfType<RouterGrid>().Single(g => g.Columns.Count == 4);
        Check(reads.SequenceEqual(new[] { "whoami" }) && form.Observation.Projects == 0 && !form.Observation.ItemLoaded,
            "An account without readable projects must not query work items.");
        Check(recent.EmptyTitle == "没有可读工单项目" && !recent.EmptyDetail.Contains("首次连接")
            && form.Observation.Status.Contains("没有可读"), "No access is a settled state, not a permanently loading grid.");
    }

    private static void ContextChangeClearsRows()
    {
        var waiting = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        var holdAccess = false;
        var item = new { work_item_id = First, work_item_number = "ZOS-1", project_key = "LAB", title = "Old scope",
            status = "pending_execution", execution = new { phase = "queued" } };
        var client = new IntakeObserverClient((args, _) => args[0] switch
        {
            "whoami" => holdAccess ? waiting.Task : Task.FromResult(Json(Access)),
            "list" => Task.FromResult(Json(JsonSerializer.Serialize(new { items = new[] { item } }))),
            "get" => Task.FromResult(Json(JsonSerializer.Serialize(new { item }))),
            "history" => Task.FromResult(Json("""{"transitions":[]} """)),
            _ => throw new InvalidOperationException("Unexpected read."),
        });
        using var form = new IntakeObserverForm(true, client, observeOnShow: false);
        Wait(form.SetItemsViewAsync(IntakeItemsView.Recent)); Wait(form.LoadItemAsync(First));
        Check(form.Observation.Recent == 1 && form.Observation.ItemLoaded, "The previous scope has loaded rows and an item.");
        holdAccess = true;
        var operation = form.LoadRecentAsync();
        Check(form.Observation.Recent == 0 && !form.Observation.ItemLoaded && form.Observation.Timeline == 0,
            "Changing the list scope clears old rows and item details before the first asynchronous access read.");
        waiting.SetException(new IntakeReadException("unavailable")); Wait(operation);
        var recent = Children(form).OfType<RouterGrid>().Single(g => g.Columns.Count == 4);
        Check(form.Observation.Recent == 0 && recent.EmptyTitle == "工单暂不可用",
            "A failed scope change must not expose the previous scope's rows under the new filter.");
    }

    private static void SequentialSelection()
    {
        var gets = new List<string>();
        var client = new IntakeObserverClient((args, _) =>
        {
            if (args[0] == "whoami") return Task.FromResult(Json(Access));
            if (args[0] == "list") return Task.FromResult(Json(JsonSerializer.Serialize(new { items = new[] { Item(First, "First"), Item(Second, "Second") } })));
            if (args[0] == "get") { gets.Add(args[1]); return Task.FromResult(Json(JsonSerializer.Serialize(new { item = Item(args[1], args[1] == First ? "First" : "Second") }))); }
            if (args[0] == "history") return Task.FromResult(Json("""{"transitions":[]} """));
            throw new InvalidOperationException("Unexpected read.");
        });
        using var form = new IntakeObserverForm(true, client, observeOnShow: false) { Opacity = 0 };
        form.SetPinned(true); Wait(form.SetItemsViewAsync(IntakeItemsView.Recent));
        var grid = Children(form).OfType<RouterGrid>().Single(g => g.Columns.Count == 4);
        foreach (var index in new[] { 0, 1 })
            typeof(DataGridView).GetMethod("OnCellClick", BindingFlags.Instance | BindingFlags.NonPublic)!
                .Invoke(grid, [new DataGridViewCellEventArgs(0, index)]);
        Check(gets.SequenceEqual(new[] { First, Second }) && form.Observation.ItemLoaded
            && Children(form).OfType<Label>().Any(l => l.Text.Contains("Second")),
            "A single click selects an item, and loading its history does not disable selecting the next item.");
        static object Item(string id, string title) => new { work_item_id = id, work_item_number = id == First ? "ZOS-1" : "ZOS-2",
            project_key = "LAB", title, status = "pending_execution", execution = new { phase = "queued" } };
    }

    private static IEnumerable<Control> Children(Control parent) => parent.Controls.Cast<Control>().SelectMany(c => new[] { c }.Concat(Children(c)));
    private static JsonElement Json(string text) { using var doc = JsonDocument.Parse(text); return doc.RootElement.Clone(); }
    private static void Wait(Task operation)
    {
        var until = Environment.TickCount64 + 5000;
        while (!operation.IsCompleted && Environment.TickCount64 < until) { Application.DoEvents(); Thread.Sleep(5); }
        Check(operation.IsCompleted, "The isolated UI read must settle."); operation.GetAwaiter().GetResult();
    }
    private static void Check(bool condition, string message) { if (!condition) throw new InvalidOperationException(message); }
}
