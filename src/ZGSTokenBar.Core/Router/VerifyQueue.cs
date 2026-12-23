using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ZGSTokenBar.Plugin.Router;

/// <summary>Waiting for a slot and waiting inside an Editor are distinct queues.</summary>
public static class VerifyQueue
{
    public const double DelayedThresholdSeconds = 60d;
    public const double StaleThresholdSeconds = 120d;
    public const double FutureSkewLimitSeconds = 30d;
    private const double MaxUnixSeconds = 253402300800d;

    public sealed record Row(string Id, string Target, string Task, string Priority, string Wait, string Reason);
    public static bool IsPoolRow(JsonElement row) => RouterJson.Text(row, "queueKind") == "verify";
    public static bool IsStandbySlot(string state, string editorMode, int? editorPid) =>
        state == "clean" && editorMode == "on_demand_gui" && editorPid is null;
    public static bool IsStandbySlot(JsonElement slot) =>
        IsStandbySlot(RouterJson.Text(slot, "state"), RouterJson.Text(slot, "editorMode"),
            RouterJson.Number(slot, "editorPid") is { } pid ? (int)pid : null);

    public static bool IsExplicitlyNotConfigured(JsonElement? payload) =>
        payload is { ValueKind: JsonValueKind.Object } root
        && !RouterJson.Boolean(root, "available")
        && root.TryGetProperty("configured", out var configured)
        && configured.ValueKind == JsonValueKind.False;

    public static bool IsExplicitlyConfigured(JsonElement? payload) =>
        payload is { ValueKind: JsonValueKind.Object } root
        && root.TryGetProperty("configured", out var configured)
        && configured.ValueKind == JsonValueKind.True;

    /// <summary>
    /// Minimum structural validation for a Verify overview payload:
    /// requires available==true, slots as a JSON array of objects, and at least one valid body section
    /// (counts object, queued array, or active array), rejecting malformed field types and bare { "available": true }.
    /// </summary>
    public static bool HasValidStructure(JsonElement? payload)
    {
        if (payload is not { ValueKind: JsonValueKind.Object } root || !RouterJson.Boolean(root, "available"))
            return false;

        if (!root.TryGetProperty("slots", out var slots) || slots.ValueKind != JsonValueKind.Array)
            return false;
        foreach (var item in slots.EnumerateArray())
        {
            if (item.ValueKind != JsonValueKind.Object) return false;
        }

        var hasCounts = CheckOptionalKind(root, "counts", JsonValueKind.Object, out var countsValid);
        var hasQueued = CheckOptionalKind(root, "queued", JsonValueKind.Array, out var queuedValid);
        var hasActive = CheckOptionalKind(root, "active", JsonValueKind.Array, out var activeValid);
        _ = CheckOptionalKind(root, "recent", JsonValueKind.Array, out var recentValid);

        if (!countsValid || !queuedValid || !activeValid || !recentValid)
            return false;

        return hasCounts || hasQueued || hasActive;
    }

    private static bool CheckOptionalKind(JsonElement root, string name, JsonValueKind expected, out bool valid)
    {
        if (!root.TryGetProperty(name, out var prop) || prop.ValueKind is JsonValueKind.Undefined or JsonValueKind.Null)
        {
            valid = true;
            return false;
        }
        valid = prop.ValueKind == expected;
        return valid;
    }

    public static VerifyFreshnessEvaluation EvaluateFreshness(JsonElement? payload, DateTimeOffset now)
    {
        if (!HasValidStructure(payload) || payload is not { } root)
            return new(VerifyObservationState.Unavailable, null, null);

        var (hasUpdatedField, updatedValid, updatedAt) = ReadOptionalTimestamp(root, "updatedAt");
        var (hasHeartbeatField, heartbeatValid, heartbeatAt) = ReadOptionalTimestamp(root, "daemonHeartbeatAt");

        if ((hasUpdatedField && !updatedValid) || (hasHeartbeatField && !heartbeatValid))
            return new(VerifyObservationState.Stale, null, null);

        // Legacy fixtures/monitors without timestamps remain readable once structurally valid.
        if (updatedAt is null && heartbeatAt is null)
            return new(VerifyObservationState.Fresh, null, null);

        var nowSeconds = now.ToUnixTimeMilliseconds() / 1000d;
        double? updatedAge = updatedAt is { } u ? nowSeconds - u : null;
        double? heartbeatAge = heartbeatAt is { } h ? nowSeconds - h : null;

        if ((updatedAge is { } ua && ua < -FutureSkewLimitSeconds)
            || (heartbeatAge is { } ha && ha < -FutureSkewLimitSeconds))
        {
            var observedTs = heartbeatAt ?? updatedAt;
            return new(VerifyObservationState.Stale, updatedAge ?? heartbeatAge, ToUtc(observedTs));
        }

        var effectiveAge = (updatedAge, heartbeatAge) switch
        {
            ({ } a, { } b) => Math.Max(a, b),
            ({ } a, null) => a,
            (null, { } b) => b,
            _ => 0d,
        };
        var observedAt = ToUtc(updatedAt is not null && heartbeatAt is not null
            ? Math.Min(updatedAt.Value, heartbeatAt.Value)
            : updatedAt ?? heartbeatAt);

        if (effectiveAge > StaleThresholdSeconds)
            return new(VerifyObservationState.Stale, effectiveAge, observedAt);
        if (effectiveAge > DelayedThresholdSeconds)
            return new(VerifyObservationState.Delayed, effectiveAge, observedAt);
        return new(VerifyObservationState.Fresh, effectiveAge, observedAt);
    }

    public static VerifyObservationState EvaluateObservation(JsonElement? payload, DateTimeOffset now) =>
        EvaluateFreshness(payload, now).State;

    public static bool Available(JsonElement? payload, DateTimeOffset now) =>
        EvaluateFreshness(payload, now).State is VerifyObservationState.Fresh or VerifyObservationState.Delayed;

    private static (bool Present, bool Valid, double? Value) ReadOptionalTimestamp(JsonElement root, string name)
    {
        if (!root.TryGetProperty(name, out var prop) || prop.ValueKind is JsonValueKind.Null or JsonValueKind.Undefined)
            return (false, true, null);
        if (prop.ValueKind == JsonValueKind.Number && prop.TryGetDouble(out var number)
            && double.IsFinite(number) && number > 0 && number < MaxUnixSeconds)
            return (true, true, number);
        return (true, false, null);
    }

    private static DateTimeOffset? ToUtc(double? seconds) =>
        seconds is { } ts && ts > 0 && ts < MaxUnixSeconds
            ? DateTimeOffset.FromUnixTimeMilliseconds((long)(ts * 1000d))
            : null;

    /// <summary>
    /// Semantic queue fingerprint excluding heartbeat timestamps (updatedAt, daemonHeartbeatAt),
    /// admission sampling noise, slot RAM, and recent history, while sharing the exact same
    /// admission validity evaluation used by VerifyPoolStatus.Read and WaitingReason.
    /// </summary>
    public static string QueueFingerprint(JsonElement? payload) =>
        QueueFingerprint(payload, DateTimeOffset.UtcNow);

    public static string QueueFingerprint(JsonElement? payload, DateTimeOffset now)
    {
        if (payload is not { ValueKind: JsonValueKind.Object } root) return "";
        var sb = new StringBuilder(512);
        sb.Append(HasValidStructure(payload) ? "1" : "0");
        sb.Append('|');

        // Share exact admission validity rules (sampledAt window, limit/testLimit bounds, daemonPid match)
        // with VerifyPoolStatus.Read / WaitingReason so effective pressure transitions invalidate the fingerprint.
        var pool = VerifyPoolStatus.Read(root, now);
        var effectivePressure = pool.Pressure is "cpu" or "memory" ? pool.Pressure : "";
        sb.Append(effectivePressure);
        sb.Append("|S:");

        var slots = RouterJson.Rows(root, "slots")
            .OrderBy(s => RouterJson.Text(s, "slotId"), StringComparer.OrdinalIgnoreCase);
        foreach (var slot in slots)
        {
            sb.Append(RouterJson.Text(slot, "slotId")).Append('\x1f')
              .Append(RouterJson.Text(slot, "displayLabel")).Append('\x1f')
              .Append(VerifySlotRegistry.NormalizePath(RouterJson.Text(slot, "projectPath")).ToLowerInvariant()).Append('\x1f')
              .Append(RouterJson.Text(slot, "repoBranchKey")).Append('\x1f')
              .Append(RouterJson.Text(slot, "editorMode")).Append('\x1f')
              .Append(RouterJson.Text(slot, "editorModeActive")).Append('\x1f')
              .Append(RouterJson.Text(slot, "state")).Append('\x1f')
              .Append(RouterJson.Text(slot, "leaseSubmissionId")).Append('\x1f');
            foreach (var cap in RouterJson.Rows(slot, "capabilities")
                .Where(c => c.ValueKind == JsonValueKind.String)
                .Select(c => c.GetString() ?? "")
                .OrderBy(c => c, StringComparer.OrdinalIgnoreCase))
            {
                sb.Append(cap).Append(',');
            }
            sb.Append(';');
        }

        sb.Append("|Q:");
        var queued = RouterJson.Rows(root, "queued")
            .Where(r => RouterJson.Text(r, "phase") == "queued" && RouterJson.Text(r, "slotId").Length == 0)
            .OrderBy(r => RouterJson.Text(r, "priority") switch { "high" => 0, "low" => 2, _ => 1 })
            .ThenBy(r => RouterJson.Number(r, "queueOrder") ?? double.MaxValue)
            .ThenBy(r => RouterJson.Text(r, "id"), StringComparer.OrdinalIgnoreCase);
        foreach (var item in queued)
        {
            sb.Append(RouterJson.Text(item, "id")).Append('\x1f')
              .Append(RouterJson.Text(item, "priority", "normal")).Append('\x1f')
              .Append(RouterJson.Integer(item, "queueOrder").ToString(CultureInfo.InvariantCulture)).Append('\x1f')
              .Append(RouterJson.Text(item, "repoBranchKey")).Append('\x1f')
              .Append(RouterJson.Text(item, "capability")).Append('\x1f')
              .Append(RouterJson.Text(item, "displayName").Trim()).Append('\x1f');
            if (RouterJson.Number(item, "createdAt") is { } created)
                sb.Append(Math.Floor(created).ToString("R", CultureInfo.InvariantCulture));
            sb.Append(';');
        }

        sb.Append("|A:");
        var active = RouterJson.Rows(root, "active")
            .OrderBy(a => RouterJson.Text(a, "id"), StringComparer.OrdinalIgnoreCase)
            .ThenBy(a => RouterJson.Text(a, "slotId"), StringComparer.OrdinalIgnoreCase);
        foreach (var item in active)
        {
            sb.Append(RouterJson.Text(item, "id")).Append('\x1f')
              .Append(RouterJson.Text(item, "slotId")).Append('\x1f')
              .Append(RouterJson.Text(item, "phase")).Append('\x1f')
              .Append(RouterJson.Text(item, "displayName").Trim()).Append(';');
        }

        return sb.ToString();
    }

    // Semantic comparison ignores heartbeat timestamps so 20s heartbeats do not flicker the queue.
    public static bool SamePayload(JsonElement? left, JsonElement? right) =>
        SamePayload(left, right, DateTimeOffset.UtcNow);

    public static bool SamePayload(JsonElement? left, JsonElement? right, DateTimeOffset now)
    {
        if (left is null && right is null) return true;
        if (left is null || right is null) return false;
        if (left.Value.ValueKind != JsonValueKind.Object || right.Value.ValueKind != JsonValueKind.Object)
            return JsonElement.DeepEquals(left.Value, right.Value);
        return string.Equals(QueueFingerprint(left, now), QueueFingerprint(right, now), StringComparison.Ordinal);
    }

    public static bool CanReuse(RouterSnapshot previous, RouterSnapshot next, DateTimeOffset now) =>
        previous.InstanceId == next.InstanceId && ReferenceEquals(previous.ProjectViews, next.ProjectViews)
        && previous.IsFresh(now) && next.IsFresh(now)
        && previous.SupportsVerifyOverview == next.SupportsVerifyOverview
        && previous.SupportsVerifyHistory == next.SupportsVerifyHistory
        && previous.EffectiveVerifyOutcome == next.EffectiveVerifyOutcome
        && SamePayload(previous.VerifyOverview, next.VerifyOverview, now)
        && (previous.VerifyOverview is null || Available(next.VerifyOverview, now)
            && Available(previous.VerifyOverview, previous.ReceivedAt));

    public static IReadOnlyList<Row> Read(JsonElement? payload, DateTimeOffset now, string? selectedSlot = null, bool allowStale = false)
    {
        if (payload is not { ValueKind: JsonValueKind.Object } root) return [];
        if (allowStale ? !HasValidStructure(payload) : !Available(payload, now)) return [];
        var slots = RouterJson.Rows(root, "slots").ToArray();
        var pool = VerifyPoolStatus.Read(root, now);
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

    internal static JsonElement Merge(JsonElement page, IReadOnlyList<Row> pool, int offset, int limit, bool verifyStale = false)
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
        if (verifyStale) merged["verifyStale"] = true;
        using var pageJson = JsonDocument.Parse(merged.ToJsonString());
        return pageJson.RootElement.Clone();
    }
}

public sealed partial class RouterMonitorClient
{
    // Reuse the same verify snapshot as the board. Never poll the verify service per row.
    public Task<JsonElement> WaitingPageAsync(RouterSnapshot snapshot, int offset, CancellationToken token, int limit) =>
        WaitingPageAsync(snapshot, offset, token, limit, slotRegistry: null, fallbackVerifyOverview: null);

    public async Task<JsonElement> WaitingPageAsync(
        RouterSnapshot snapshot,
        int offset,
        CancellationToken token,
        int limit,
        VerifySlotRegistry? slotRegistry,
        JsonElement? fallbackVerifyOverview = null)
    {
        offset = Math.Max(0, offset);
        limit = PageLimit(limit);
        var now = DateTimeOffset.UtcNow;
        var effectiveOverview = VerifyQueue.HasValidStructure(snapshot.VerifyOverview)
            ? snapshot.VerifyOverview
            : VerifyQueue.HasValidStructure(fallbackVerifyOverview)
                ? fallbackVerifyOverview
                : null;
        var registry = VerifySlotRegistry.Merge(slotRegistry, effectiveOverview, snapshot.Projects);

        string? slotId = null;
        if (snapshot.ProjectKey != AllProjects)
        {
            slotId = registry.ResolveSlotIdForProjectKey(snapshot.Projects, snapshot.ProjectKey);
            if (string.IsNullOrEmpty(slotId))
                return await QueueAsync(snapshot.ProjectKey, offset, token, limit).ConfigureAwait(false);
        }

        var observation = VerifyQueue.EvaluateObservation(snapshot.VerifyOverview, now);
        var useStaleFallback = snapshot.SupportsVerifyOverview
            && observation is VerifyObservationState.Stale or VerifyObservationState.Unavailable
            && fallbackVerifyOverview is not null
            && VerifyQueue.HasValidStructure(effectiveOverview);

        var waiting = useStaleFallback
            ? VerifyQueue.Read(effectiveOverview, now, slotId, allowStale: true)
            : VerifyQueue.Read(snapshot.VerifyOverview, now, slotId, allowStale: false);

        var directOffset = Math.Max(0, offset - waiting.Count);
        var direct = await QueueAsync(snapshot.ProjectKey, directOffset, token, limit).ConfigureAwait(false);

        if (waiting.Count == 0) return direct;

        // Never drop an established Verify prefix if the observation crossed the staleness boundary mid-read;
        // preserve the merged page and mark it stale so rows do not vanish or shift pages.
        var verifyStale = useStaleFallback || !VerifyQueue.Available(effectiveOverview, DateTimeOffset.UtcNow);
        return VerifyQueue.Merge(direct, waiting, offset, limit, verifyStale);
    }
}
