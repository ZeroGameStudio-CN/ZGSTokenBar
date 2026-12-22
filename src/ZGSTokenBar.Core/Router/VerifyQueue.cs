using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ZGSTokenBar.Plugin.Router;

/// <summary>Waiting for a slot and waiting inside an Editor are distinct queues.</summary>
public static class VerifyQueue
{
    public sealed record Row(string Id, string Target, string Task, string Priority, string Wait, string Reason);
    public static bool IsPoolRow(JsonElement row) => RouterJson.Text(row, "queueKind") == "verify";
    public static bool IsStandbySlot(string state, string editorMode, int? editorPid) =>
        state == "clean" && editorMode == "on_demand_gui" && editorPid is null;
    public static bool IsStandbySlot(JsonElement slot) =>
        IsStandbySlot(RouterJson.Text(slot, "state"), RouterJson.Text(slot, "editorMode"),
            RouterJson.Number(slot, "editorPid") is { } pid ? (int)pid : null);

    public static bool Available(JsonElement? payload, DateTimeOffset now) =>
        payload is { ValueKind: JsonValueKind.Object } root && RouterJson.Boolean(root, "available")
        && (RouterJson.Number(root, "updatedAt") is not { } ts || now.ToUnixTimeSeconds() - ts is >= -5 and <= 120);

    // A new poll can decode the same immutable observation into a different document.
    public static bool SamePayload(JsonElement? left, JsonElement? right) =>
        Nullable.Equals(left, right)
        || (left is { } a && right is { } b && JsonElement.DeepEquals(a, b));

    public static bool CanReuse(RouterSnapshot previous, RouterSnapshot next, DateTimeOffset now) =>
        previous.InstanceId == next.InstanceId && ReferenceEquals(previous.ProjectViews, next.ProjectViews)
        && previous.IsFresh(now) && next.IsFresh(now)
        && previous.SupportsVerifyOverview == next.SupportsVerifyOverview
        && previous.SupportsVerifyHistory == next.SupportsVerifyHistory
        && SamePayload(previous.VerifyOverview, next.VerifyOverview)
        && (previous.VerifyOverview is null || Available(next.VerifyOverview, now)
            && Available(previous.VerifyOverview, previous.ReceivedAt));

    public static IReadOnlyList<Row> Read(JsonElement? payload, DateTimeOffset now, string? selectedSlot = null)
    {
        if (!Available(payload, now) || payload is not { } root) return [];
        var slots = RouterJson.Rows(root, "slots").ToArray();
        var pool = VerifyPoolStatus.Read(root);
        var rows = new List<Row>();
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var item in RouterJson.Rows(root, "queued")
            .Where(r => RouterJson.Text(r, "phase") == "queued" && RouterJson.Text(r, "slotId").Length == 0)
            .OrderBy(r => RouterJson.Text(r, "priority") switch { "high" => 0, "low" => 2, _ => 1 })
            .ThenBy(r => RouterJson.Number(r, "queueOrder") ?? double.MaxValue))
        {
            var id = RouterJson.Text(item, "id");
            if (id.Length == 0 || !seen.Add(id)) continue;
            var branch = RouterJson.Text(item, "repoBranchKey");
            var capability = RouterJson.Text(item, "capability");
            var matches = slots.Where(s => branch.Length > 0 && RouterJson.Text(s, "repoBranchKey") == branch
                && Matches(s, capability)).ToArray();
            if (selectedSlot != null && !matches.Any(s => RouterJson.Text(s, "slotId") == selectedSlot)) continue;
            var project = branch.Split(':', 2)[0];
            if (project == "ZGSProject_5") project = "P5";
            var role = capability switch { "gui" => "GUI", "headless" => "无头", _ => "验证池" };
            var target = (project + " " + role).Trim();
            if (matches.Length == 1 && RouterJson.Text(matches[0], "displayLabel") is { Length: > 0 } label)
                target = label;
            var reason = WaitingReason(matches, pool);
            var seconds = RouterJson.Number(item, "createdAt");
            var wait = "—";
            if (seconds is > 0 && seconds <= now.ToUnixTimeSeconds() + 5)
            {
                var t = TimeSpan.FromSeconds(Math.Max(0, now.ToUnixTimeSeconds() - Math.Floor(seconds.Value)));
                wait = t.TotalHours >= 1 ? string.Create(CultureInfo.InvariantCulture, $"{(int)t.TotalHours}:{t.Minutes:00}:{t.Seconds:00}")
                    : string.Create(CultureInfo.InvariantCulture, $"{t.Minutes}:{t.Seconds:00}");
            }
            var name = RouterJson.Text(item, "displayName").Trim();
            if (name.Length == 0) name = $"验证单 #{RouterJson.Integer(item, "queueOrder")}";
            rows.Add(new(id, target, name, RouterJson.Text(item, "priority", "normal"), wait, reason));
        }
        return rows;
    }

    private static bool Matches(JsonElement slot, string capability)
    {
        var mode = RouterJson.Text(slot, "editorMode");
        return capability switch
        {
            "headless" => mode is "batchmode" or "on_demand_gui"
                || RouterJson.Rows(slot, "capabilities").Any(c => c.ValueKind == JsonValueKind.String && c.GetString() == "headless"),
            "gui" => mode is "gui" or "on_demand_gui" || RouterJson.Rows(slot, "capabilities")
                .Any(c => c.ValueKind == JsonValueKind.String && c.GetString() is "gui" or "recorder"),
            _ => false,
        };
    }

    private static string WaitingReason(JsonElement[] slots, VerifyPoolStatus pool)
    {
        var states = slots.Select(s => RouterJson.Text(s, "state")).Where(s => s != "offline").ToArray();
        if (states.Length == 0) return slots.Length == 0 ? "等待匹配槽位" : "槽位离线";
        if (states.All(s => s == "dirty_blocked")) return "槽位待清场";
        if (states.All(s => s is "dirty_blocked" or "reclaiming")) return "正在回收";
        if (states.All(s => s != "clean")) return "等待空闲槽";
        return pool.Pressure is "cpu" or "memory" ? pool.PressureLabel : "等待分槽";
    }

    internal static JsonElement Merge(JsonElement page, IReadOnlyList<Row> pool, int offset, int limit)
    {
        var items = new JsonArray();
        foreach (var item in pool.Skip(offset).Take(limit))
            items.Add(new JsonObject
            {
                ["queueKind"] = "verify", ["id"] = "verify:" + item.Id,
                ["task"] = $"{item.Target} · {item.Task}", ["source"] = item.Reason,
                ["queuePriority"] = item.Priority, ["wait"] = item.Wait,
            });
        if (RouterJson.Field(page, "items").ValueKind != JsonValueKind.Array ||
            RouterJson.Number(page, "total") is not >= 0 || RouterJson.Field(page, "items").GetArrayLength() > limit)
            throw new InvalidDataException("Invalid Editor queue page.");
        foreach (var row in RouterJson.Rows(page, "items").Take(limit - items.Count))
            items.Add(JsonNode.Parse(row.GetRawText()));
        var merged = new JsonObject
        {
            ["items"] = items, ["offset"] = offset, ["limit"] = limit,
            ["total"] = checked(pool.Count + RouterJson.Integer(page, "total")), ["verifyWaiting"] = pool.Count,
        };
        using var pageJson = JsonDocument.Parse(merged.ToJsonString());
        return pageJson.RootElement.Clone();
    }
}

public sealed partial class RouterMonitorClient
{
    // Reuse the same verify snapshot as the board. Never poll the verify service per row.
    public async Task<JsonElement> WaitingPageAsync(RouterSnapshot snapshot, int offset, CancellationToken token, int limit)
    {
        offset = Math.Max(0, offset);
        limit = PageLimit(limit);
        string? slotId = null;
        if (snapshot.ProjectKey != AllProjects)
        {
            var project = snapshot.Projects.EnumerateArray()
                .FirstOrDefault(r => RouterJson.Text(r, "key") == snapshot.ProjectKey);
            var path = RouterJson.Text(project, "projectPath").Replace('\\', '/').TrimEnd('/');
            if (snapshot.VerifyOverview is { } overview)
                slotId = RouterJson.Text(RouterJson.Rows(overview, "slots").FirstOrDefault(s =>
                    path.Length > 0 ? string.Equals(path, RouterJson.Text(s, "projectPath").Replace('\\', '/').TrimEnd('/'), StringComparison.OrdinalIgnoreCase)
                    : RouterJson.Text(project, "name") == RouterJson.Text(s, "slotId")), "slotId");
            if (string.IsNullOrEmpty(slotId)) return await QueueAsync(snapshot.ProjectKey, offset, token, limit).ConfigureAwait(false);
        }
        var waiting = VerifyQueue.Read(snapshot.VerifyOverview, DateTimeOffset.UtcNow, slotId);
        var directOffset = Math.Max(0, offset - waiting.Count);
        var direct = await QueueAsync(snapshot.ProjectKey, directOffset, token, limit).ConfigureAwait(false);
        if (waiting.Count > 0 && !VerifyQueue.Available(snapshot.VerifyOverview, DateTimeOffset.UtcNow))
            return directOffset == offset ? direct : await QueueAsync(snapshot.ProjectKey, offset, token, limit).ConfigureAwait(false);
        return waiting.Count == 0 ? direct : VerifyQueue.Merge(direct, waiting, offset, limit);
    }
}
