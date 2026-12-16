using System.Text.Json;
using System.Drawing;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

internal static partial class RouterModuleTests
{
    private static void VerifyWaitingChecks(string? directory = null)
    {
        var now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        var slotKey = new string('e', 64);
        var guiKey = new string('b', 64);
        const string head = @"D:\unity\projects\_workspaces\POB_Verify_01";
        const string gui = @"D:\unity\projects\_workspaces\POB_Verify_03";
        object Wait(int i, string title, string capability = "headless", string phase = "queued", string slotId = "") =>
            new { id = i.ToString("x32"), displayName = title, capability, phase, slotId, repoBranchKey = "POB:/main",
                priority = i == 2 ? "high" : "normal", createdAt = now - (764 - 37 * i), queueOrder = i };
        var overview = JsonSerializer.SerializeToElement(new
        {
            available = true, updatedAt = now, counts = new { running = 1, blockedSlots = 1, active = 11, blocked = 10, queued = 9 },
            slots = new object[] {
                new { slotId = "POB_Verify_01", displayLabel = "POB 无头", projectPath = head, editorMode = "batchmode",
                    state = "leased", loadedChangeset = 20367, repoBranchKey = "POB:/main" },
                new { slotId = "POB_Verify_03", displayLabel = "POB GUI", projectPath = gui, editorMode = "gui",
                    state = "dirty_blocked", pendingCount = 22, loadedChangeset = 20367, repoBranchKey = "POB:/main",
                    dirtySummary = new { unexpected = new[] { new { relativePath = "Assets/Test.mat" } } } },
            },
            queued = new[] {
                Wait(1, "房间光照绑定"), Wait(2, "存档兼容性回归"), Wait(3, "战斗提示录屏", "gui"),
                Wait(4, "输入设置"), Wait(5, "本地化"), Wait(6, "主菜单"),
                Wait(7, "房间切换"), Wait(8, "角色动效", "gui"), Wait(9, "反馈入口"),
                Wait(9, "重复"), Wait(10, "已分配", slotId: "POB_Verify_01"), Wait(11, "已取消", phase: "cancelled"),
            },
        });
        using var handler = new Fixture {
            Empty = true, EmptyQueue = true, AdvertiseVerifyOverview = true, VerifyOverviewPayload = overview,
            ProjectCatalog = JsonSerializer.SerializeToElement(new[] {
                new { key=Fixture.Project, name="POB", projectPath=@"D:\unity\projects\POB", pending=0, recorded=0, mode="direct", running=false, legacyTasks=0 },
                new { key=slotKey, name="POB_Verify_01", projectPath=head, pending=0, recorded=0, mode="direct", running=false, legacyTasks=0 },
                new { key=guiKey, name="POB_Verify_03", projectPath=gui, pending=0, recorded=0, mode="direct", running=false, legacyTasks=0 },
            })
        };
        using var client = new RouterMonitorClient(handler);
        var all = client.SnapshotAsync(RouterMonitorClient.AllProjects).GetAwaiter().GetResult();
        var captured = DateTimeOffset.FromUnixTimeSeconds(now);
        var boundary = all with { ReceivedAt = captured, QueueObservedAt = now,
            VerifyOverview = JsonSerializer.SerializeToElement(new { available = true, updatedAt = now - 115 }) };
        Check(VerifyQueue.CanReuse(boundary, boundary, captured.AddSeconds(4))
            && VerifyQueue.CanReuse(boundary, boundary with { VerifyOverview = JsonSerializer.SerializeToElement(
                new { available = true, updatedAt = now - 115 }) }, captured.AddSeconds(4))
            && !VerifyQueue.CanReuse(boundary, boundary, captured.AddSeconds(6))
            && !VerifyQueue.CanReuse(boundary, boundary with { VerifyOverview = null }, captured)
            && !VerifyQueue.CanReuse(boundary, boundary with { VerifyOverview = overview }, captured),
            "Queue reuse requires the same live Verify payload even when Editor views are identical");
        JsonElement Page(RouterSnapshot snapshot, int offset, int limit = 3) =>
            client.WaitingPageAsync(snapshot, offset, default, limit).GetAwaiter().GetResult();
        var first = Page(all, 0);
        var items = RouterJson.Rows(first, "items").ToArray();
        Check(RouterJson.Integer(first, "total") == 9 && items.Length == 3 && items.All(VerifyQueue.IsPoolRow)
            && RouterJson.Text(items[0], "task") == "POB 无头 · 存档兼容性回归"
            && RouterJson.Text(items[0], "wait").Contains(':') && RouterJson.Text(items[2], "source") == "槽位待清场",
            "All-project queue shows valid unassigned verify work, ordered by priority and not hidden by blocks");
        Check(RouterJson.Rows(Page(all, 6), "items").Last().GetProperty("task").GetString() == "POB 无头 · 反馈入口"
            && handler.Routes.Count(r => r.AbsolutePath == "/api/verify/overview") == 1,
            "All verify pages reuse one observation, including rows beyond the old six-row preview");
        var primary = all with { ProjectKey = Fixture.Project };
        var filtered = all with { ProjectKey = slotKey };
        Check(RouterJson.Integer(Page(primary, 0), "total") == 0 &&
            RouterJson.Integer(Page(filtered, 0), "total") == 7 &&
            RouterJson.Integer(Page(all with { ProjectKey = guiKey }, 0), "total") == 2,
            "Slot selection includes only that pool role and leaves manual primary isolated");
        Check(VerifyQueue.Read(null, DateTimeOffset.UtcNow).Count == 0 &&
            VerifyQueue.Read(overview, DateTimeOffset.UtcNow.AddMinutes(4)).Count == 0,
            "Unavailable and old observations cannot invent queued operations");
        handler.Empty = handler.EmptyQueue = false;
        var mixed = Page(filtered, 6);
        var mixedRows = RouterJson.Rows(mixed, "items").ToArray();
        Check(RouterJson.Integer(mixed,"total") == 48 && mixedRows.Length == 3 && VerifyQueue.IsPoolRow(mixedRows[0])
            && !VerifyQueue.IsPoolRow(mixedRows[1]) && RouterJson.Integer(mixedRows[1],"rank") == 1
            && RouterJson.Integer(RouterJson.Rows(Page(filtered, 9), "items").First(), "rank") == 3,
            "Mixed pages keep original Editor rank/version and never skip a row at the boundary");
        handler.Empty = handler.EmptyQueue = true;
        using var form = new RouterMonitorForm(new RouterMonitorClient(handler), observe: false)
        { Opacity = 0, ShowInTaskbar = false, StartPosition = System.Windows.Forms.FormStartPosition.Manual, Location = new(-30000, -30000) };
        var area = new Rectangle(-30000, -30000, 1920, 1050);
        form.ConfigureFor(new Rectangle(area.X+400, area.Bottom, 48, 44), true, 1.5f, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), area);
        form.Show();
        Pump(form.RefreshViewAsync());
        var controls = AllControls(form).ToArray();
        var grid = controls.OfType<RouterGrid>().Single(g => g.Columns.Contains("priority"));
        Check(grid.Visible && grid.RowCount > 0 && grid.Rows[0].Tag is JsonElement v && VerifyQueue.IsPoolRow(v),
            "The native queue must not collapse when Editor queue is empty and pool is waiting");
        if (directory != null) Save(form, Path.Combine(directory, "router-verify-waiting.png"));
        var board = controls.OfType<RouterVerifyBoard>().Single();
        Pump(form.InspectVerifySlotAsync(board.Model.Slots.First(x => x.EditorMode == "batchmode")));
        Pump(form.SetDetailsAsync(true));
        grid.ClearSelection();
        grid.Rows[0].Selected = true;
        var cancel = controls.OfType<RouterButton>().Single(b => b.AccessibleName == "取消排队任务");
        Check(form.SelectedSlot == "POB_Verify_01" && grid.Rows[0].Tag is JsonElement row && VerifyQueue.IsPoolRow(row)
            && grid.Rows.Cast<DataGridViewRow>().All(r => r.Cells["task"].Value is string t && t.StartsWith("POB 无头"))
            && !cancel.Enabled,
            "Never send direct Editor controls for unassigned Verify requests");
        if (directory != null) Save(form, Path.Combine(directory, "router-verify-filter.png"));
        var next = controls.OfType<Button>().Single(b => b.AccessibleName == "队列下一页");
        var firstId = RouterJson.Text((JsonElement)grid.Rows[0].Tag!, "id");
        next.PerformClick();
        var pageTwoId = RouterJson.Text((JsonElement)grid.Rows[0].Tag!, "id");
        Check(pageTwoId != firstId, "The second slot queue page is visible");
        handler.HoldQueue = new(TaskCreationOptions.RunContinuationsAsynchronously);
        var pending = form.RefreshQueueAsync();
        using var cloned = JsonDocument.Parse(overview.GetRawText());
        form.ApplySnapshot(form.Snapshot! with { VerifyOverview = cloned.RootElement.Clone() });
        handler.HoldQueue.SetResult();
        Pump(pending);
        Check(grid.RowCount > 0 && RouterJson.Text((JsonElement)grid.Rows[0].Tag!, "id") == pageTwoId,
            "An equivalent poll during the queue read preserves page two");
        handler.Empty = handler.EmptyQueue = false;
        handler.HoldQueue = new(TaskCreationOptions.RunContinuationsAsynchronously);
        pending = form.RefreshQueueAsync();
        form.ApplySnapshot(form.Snapshot! with { VerifyOverview = null });
        handler.HoldQueue.SetResult();
        Pump(pending);
        handler.HoldQueue = null;
        Check(grid.RowCount > 0 && grid.Columns["source"]!.HeaderText == "来源"
            && grid.Rows.Cast<DataGridViewRow>().All(r => !VerifyQueue.IsPoolRow((JsonElement)r.Tag!))
            && RouterJson.Integer((JsonElement)grid.Rows[0].Tag!, "rank") > 1,
            "Pool disconnect during a read restores the same Editor page without a stale Verify prefix");
    }
}
