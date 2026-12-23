using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ZGSTokenBar.Plugin.Router;

public sealed partial class RouterMonitorClient
{
    public const string AllProjects = "all";
    private sealed record Catalog(JsonElement Projects, DateTimeOffset At);
    private Catalog? _allCatalog;

    public static bool HasActiveEditorWindow(JsonElement view) =>
        RouterJson.Boolean(RouterJson.Field(view, "editorWindow"), "admissionPaused");

    private static bool HasUnconfirmedSummary(JsonElement row)
    {
        if (row.ValueKind != JsonValueKind.Object) return false;
        if (RouterJson.Boolean(row, "summaryStale")) return true;
        // Legacy monitors omit summaryObservedAt completely; an explicit null, invalid, aged, or skewed value means unconfirmed.
        if (row.TryGetProperty("summaryObservedAt", out var observedProp)
            && observedProp.ValueKind != JsonValueKind.Undefined)
        {
            if (observedProp.ValueKind == JsonValueKind.Null) return true;
            var obsVal = RouterJson.Number(row, "summaryObservedAt");
            if (obsVal is not > 0) return true;
            var age = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d - obsVal.Value;
            if (age > 10d || age < -5d) return true;
        }
        return false;
    }

    private static bool ProjectNeedsViewRead(JsonElement row) =>
        RouterJson.Text(row, "mode") != "direct"
        || RouterJson.Number(row, "pending") != 0
        || RouterJson.Field(row, "running").ValueKind != JsonValueKind.False
        || RouterJson.Number(row, "legacyTasks") != 0
        || RouterJson.Text(row, "windowPhase").Length > 0
        || HasUnconfirmedSummary(row);

    private static bool ProjectMayHaveQueue(JsonElement row) =>
        RouterJson.Number(row, "pending") is null or > 0
        || (RouterJson.Text(row, "mode") is { Length: > 0 } mode && mode != "direct")
        || HasUnconfirmedSummary(row);

    private static bool ProjectMayHaveHistory(JsonElement row) =>
        RouterJson.Number(row, "recorded") is null or > 0
        || RouterJson.Number(row, "pending") is null or > 0
        || HasUnconfirmedSummary(row);

    private static bool ProjectRequiresMandatoryViewRead(JsonElement row, string? includeProjectKey) =>
        (includeProjectKey is not null && RouterJson.Text(row, "key") == includeProjectKey)
        || (!HasUnconfirmedSummary(row) && (
            RouterJson.Text(row, "mode") != "direct"
            || RouterJson.Number(row, "pending") != 0
            || RouterJson.Field(row, "running").ValueKind != JsonValueKind.False
            || RouterJson.Number(row, "legacyTasks") != 0
            || RouterJson.Text(row, "windowPhase").Length > 0));

    private async Task<RouterSnapshot> AllSnapshotAsync(
        string instance,
        JsonElement projects,
        bool supportsVerify,
        bool supportsVerifyHistory,
        Task<(VerifyFetchOutcome Outcome, JsonElement? Payload)> verifyTask,
        CancellationTokenSource verifyCts,
        CancellationToken token,
        string? includeProjectKey)
    {
        // This poll's project catalog already covers confirmed idle direct queues.
        // Keep individual reads for active/handoff/window projects, incomplete legacy metadata,
        // and any row flagged summaryStale=true or summaryObservedAt=null.
        var projectsToRead = projects.EnumerateArray().Where(row => ProjectNeedsViewRead(row)
            || (includeProjectKey is not null && RouterJson.Text(row, "key") == includeProjectKey)).ToArray();
        var viewsTask = MapProjectsAsync(projectsToRead, async row =>
        {
            var key = RouterJson.Text(row, "key");
            var mandatory = ProjectRequiresMandatoryViewRead(row, includeProjectKey);
            try
            {
                var viewRow = await ProjectViewAsync(key, token).ConfigureAwait(false);
                return (Project: row, View: (JsonElement?)viewRow, Failed: false);
            }
            catch (Exception error) when (!mandatory && !token.IsCancellationRequested
                && error is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException)
            {
                // Bounded fallback for summaryStale/unobserved rows: preserve healthy peers while marking aggregate incomplete.
                return (Project: row, View: (JsonElement?)null, Failed: true);
            }
        }, token);
        (JsonElement Project, JsonElement? View, bool Failed)[] readResults;
        try
        {
            readResults = await viewsTask.ConfigureAwait(false);
        }
        catch
        {
            verifyCts.Cancel();
            try { await verifyTask.ConfigureAwait(false); }
            catch (OperationCanceledException) { }
            throw;
        }
        var (verifyOutcome, verifyPayload) = await verifyTask.ConfigureAwait(false);
        var hasIncompleteCatalog = readResults.Any(item => item.Failed);
        var views = readResults.Where(item => item.View is not null)
            .Select(item => (item.Project, View: item.View!.Value))
            .ToArray();
        var active = views.Where(row => RouterJson.IsHex(RouterJson.Text(row.View, "requestId"), 32)
                || HasActiveEditorWindow(row.View))
            .OrderBy(row => RouterJson.Text(row.Project, "name"), StringComparer.OrdinalIgnoreCase)
            .ThenBy(row => RouterJson.Text(row.Project, "key"), StringComparer.Ordinal)
            .Select(row => new RouterActiveProject(RouterJson.Text(row.Project, "name"), row.View)).ToArray();
        var observedViews = new Dictionary<string, JsonElement>(StringComparer.Ordinal);
        foreach (var row in views)
            observedViews[RouterJson.Text(row.Project, "key")] = row.View;
        var queued = observedViews.Values.Sum(row => RouterJson.Integer(row, "queuedCount"));
        // Never fabricate a fresh UtcNow aggregate observedAt when an unconfirmed/stale catalog row failed direct read.
        var observed = hasIncompleteCatalog
            ? 0d
            : views.Select(row => RouterJson.Number(row.View, "observedAt"))
                .DefaultIfEmpty(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d)
                .Min();
        var tones = views.Select(row => RouterJson.Text(row.View, "tone")).ToArray();
        var tone = tones.Any(value => value is "negative" or "failed" or "attention" or "danger") ? "negative"
            : hasIncompleteCatalog || tones.Any(value => value is "warning" or "cleanup") ? "warning"
            : active.Length > 0 ? "running" : queued > 0 ? "waiting" : "idle";
        var jobCount = active.Count(item => RouterJson.IsHex(RouterJson.Text(item.View, "requestId"), 32));
        var windowCount = active.Length - jobCount;
        var headline = jobCount > 0 && windowCount > 0 ? $"{jobCount} 个任务 · {windowCount} 个窗口"
            : jobCount > 0 ? $"{jobCount} 个任务"
            : active.Length == 1 ? RouterJson.Text(active[0].View, "headline", "外部窗口")
            : active.Length > 1 ? $"{active.Length} 个外部窗口"
            : hasIncompleteCatalog ? "状态未确认"
            : queued > 0 ? "等待调度" : "空闲";
        var view = Element(new JsonObject {
            ["projectKey"] = AllProjects, ["observedAt"] = observed, ["queuedCount"] = queued, ["activeCount"] = active.Length,
            ["headline"] = headline,
            ["tone"] = tone, ["requestId"] = "",
        });
        observedViews[AllProjects] = view;
        return new(instance, AllProjects, projects, view, DateTimeOffset.UtcNow)
        {
            QueuedCount = queued, ProjectViews = observedViews, QueueObservedAt = observed, ActiveProjects = active,
            SupportsVerifyOverview = supportsVerify, SupportsVerifyHistory = supportsVerifyHistory,
            VerifyFetchOutcome = verifyOutcome, VerifyOverview = verifyPayload,
            HasIncompleteCatalog = hasIncompleteCatalog,
        };
    }

    private async Task<JsonElement> ProjectCatalogAsync(CancellationToken token)
    {
        var cached = _allCatalog;
        if (cached is not null && DateTimeOffset.UtcNow - cached.At < TimeSpan.FromSeconds(10)) return cached.Projects;
        var projects = await ReadAsync("api/projects", token).ConfigureAwait(false);
        if (projects.ValueKind != JsonValueKind.Array || projects.GetArrayLength() > 128) throw new InvalidDataException("Invalid project catalog.");
        foreach (var row in projects.EnumerateArray())
        {
            if (row.ValueKind != JsonValueKind.Object || !RouterJson.IsHex(RouterJson.Text(row, "key"), 64))
                throw new InvalidDataException("Invalid project catalog entry.");
        }
        _allCatalog = new(projects, DateTimeOffset.UtcNow);
        return projects;
    }

    private async Task<JsonElement> AllPageAsync(bool history, string kind, string outcome, string day, string query,
        int offset, int limit, CancellationToken token) =>
        (await ReadAllPageAsync(history, kind, outcome, day, query, offset, limit, token, null).ConfigureAwait(false)).Page;

    // The overview already reads each project's first window. Keep just the requested
    // history alongside the aggregate, with the same redaction as a single-project read.
    public Task<(JsonElement Page, JsonElement? ProjectHistory)> OverviewHistoryAsync(
        string project, string kind, string outcome, string day, string query, int limit, CancellationToken token) =>
        ReadAllPageAsync(true, kind, outcome, day, query, 0, PageLimit(limit), token, Project(project));

    private async Task<(JsonElement Page, JsonElement? ProjectHistory)> ReadAllPageAsync(
        bool history, string kind, string outcome, string day, string query, int offset, int limit,
        CancellationToken token, string? keepProject)
    {
        offset = Math.Max(0, offset);
        var projects = await ProjectCatalogAsync(token).ConfigureAwait(false);
        var candidateProjects = projects.EnumerateArray().Where(history ? ProjectMayHaveHistory : ProjectMayHaveQueue).ToArray();
        var pages = await MapProjectsAsync(candidateProjects, async project =>
        {
            var key = RouterJson.Text(project, "key");
            var prefix = new List<JsonElement>();
            JsonElement metadata = default;
            var total = 0;
            var target = Math.Max(limit, checked(offset + limit));
            do
            {
                var size = Math.Min(100, target - prefix.Count);
                var page = history ? await ProjectHistoryAsync(key, kind, HistoryOutcome(project, outcome), day, query, prefix.Count, size, token, slotDetails: prefix.Count == 0).ConfigureAwait(false)
                    : await QueueAsync(key, prefix.Count, token, size).ConfigureAwait(false);
                if (!history || prefix.Count == 0)
                {
                    total = RouterJson.Integer(page, "total");
                    metadata = page;
                }
                var rows = RouterJson.Rows(page, "items").ToArray();
                prefix.AddRange(rows);
                if (rows.Length == 0) break;
            } while (prefix.Count < target && prefix.Count < total);
            return (Project: project, Rows: prefix, Total: total, Metadata: metadata);
        }, token).ConfigureAwait(false);
        var entries = pages.SelectMany(page =>
        {
            var projectKey = RouterJson.Text(page.Project, "key");
            var projectName = RouterJson.Text(page.Project, "name");
            return page.Rows.Select(row => (
                ProjectKey: projectKey,
                ProjectName: projectName,
                Row: row,
                CreatedAt: history && DateTimeOffset.TryParse(
                    RouterJson.HistoryCreatedLocal(row),
                    CultureInfo.InvariantCulture,
                    DateTimeStyles.None,
                    out var at)
                    ? at
                    : DateTimeOffset.MinValue,
                Id: RouterJson.Text(row, "id"),
                Rank: RouterJson.Integer(row, "rank")));
        });
        var ordered = history
            ? entries.OrderByDescending(entry => entry.CreatedAt)
                .ThenBy(entry => entry.Id, StringComparer.Ordinal)
            : entries.OrderBy(entry => entry.ProjectName, StringComparer.Ordinal)
                .ThenBy(entry => entry.ProjectKey, StringComparer.Ordinal)
                .ThenBy(entry => entry.Rank);

        using var buffer = new MemoryStream(16384);
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartObject();

            writer.WriteStartArray("items");
            foreach (var entry in ordered.Skip(offset).Take(limit))
            {
                writer.WriteStartObject();
                if (entry.Row.ValueKind == JsonValueKind.Object)
                {
                    foreach (var prop in entry.Row.EnumerateObject())
                    {
                        if (prop.Name is "projectKey" or "projectName" or "task") continue;
                        prop.WriteTo(writer);
                    }
                }
                writer.WriteString("projectKey", entry.ProjectKey);
                writer.WriteString("projectName", entry.ProjectName);
                writer.WriteString("task", entry.ProjectName + " · " + RouterJson.HistoryTask(entry.Row));
                writer.WriteEndObject();
            }
            writer.WriteEndArray();

            writer.WriteNumber("total", pages.Sum(page => page.Total));
            writer.WriteNumber("offset", offset);
            writer.WriteNumber("limit", limit);

            if (pages.All(page => page.Total == 0 || RouterJson.Field(page.Metadata, "counts").ValueKind == JsonValueKind.Object))
            {
                writer.WriteStartObject("counts");
                writer.WriteNumber("completed", pages.Sum(page => RouterJson.Integer(RouterJson.Field(page.Metadata, "counts"), "completed")));
                writer.WriteNumber("failed", pages.Sum(page => RouterJson.Integer(RouterJson.Field(page.Metadata, "counts"), "failed")));
                writer.WriteNumber("cancelled", pages.Sum(page => RouterJson.Integer(RouterJson.Field(page.Metadata, "counts"), "cancelled")));
                writer.WriteEndObject();
            }

            writer.WriteStartArray("days");
            var completeDays = pages.All(page => RouterJson.Field(page.Metadata, "days").ValueKind == JsonValueKind.Array);
            foreach (var group in (completeDays ? pages : []).SelectMany(page => RouterJson.Rows(page.Metadata, "days"))
                .Select(row => (Row: row, Date: RouterJson.Text(row, "date")))
                .Where(entry => entry.Date.Length > 0)
                .GroupBy(entry => entry.Date, StringComparer.Ordinal)
                .OrderByDescending(group => group.Key, StringComparer.Ordinal))
            {
                writer.WriteStartObject();
                writer.WriteString("date", group.Key);
                var hasTotal = group.Any(entry => entry.Row.ValueKind == JsonValueKind.Object
                    && entry.Row.TryGetProperty("total", out var totalProp)
                    && totalProp.ValueKind == JsonValueKind.Number);
                if (hasTotal) writer.WriteNumber("total", group.Sum(entry => RouterJson.Integer(entry.Row, "total")));

                var hasCounts = group.Any(entry => RouterJson.Field(entry.Row, "counts").ValueKind == JsonValueKind.Object);
                if (hasCounts)
                {
                    writer.WriteStartObject("counts");
                    writer.WriteNumber("completed", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "counts"), "completed")));
                    writer.WriteNumber("failed", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "counts"), "failed")));
                    writer.WriteNumber("cancelled", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "counts"), "cancelled")));
                    writer.WriteNumber("pending", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "counts"), "pending")));
                    writer.WriteEndObject();
                }

                var hasDurations = group.Any(entry => RouterJson.Field(entry.Row, "durations").ValueKind == JsonValueKind.Object);
                if (hasDurations)
                {
                    writer.WriteStartObject("durations");
                    writer.WriteNumber("dispatchedCount", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "durations"), "dispatchedCount")));
                    writer.WriteNumber("measuredCount", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "durations"), "measuredCount")));
                    writer.WriteNumber("occupiedSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "occupiedSeconds") ?? 0d), 3));
                    writer.WriteNumber("executionSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "executionSeconds") ?? 0d), 3));
                    writer.WriteNumber("cleanupSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "cleanupSeconds") ?? 0d), 3));
                    writer.WriteNumber("editorActiveSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "editorActiveSeconds") ?? 0d), 3));
                    writer.WriteNumber("routerOverheadSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "routerOverheadSeconds") ?? 0d), 3));
                    writer.WriteNumber("nonEditorScriptSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "nonEditorScriptSeconds") ?? 0d), 3));
                    writer.WriteNumber("unmeasuredSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "unmeasuredSeconds") ?? 0d), 3));
                    writer.WriteNumber("zeroEditorScriptCount", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "durations"), "zeroEditorScriptCount")));
                    writer.WriteNumber("readyToDispatchSeconds", Math.Round(group.Sum(entry => RouterJson.Number(RouterJson.Field(entry.Row, "durations"), "readyToDispatchSeconds") ?? 0d), 3));
                    writer.WriteNumber("readyToDispatchSamples", group.Sum(entry => RouterJson.Integer(RouterJson.Field(entry.Row, "durations"), "readyToDispatchSamples")));
                    writer.WriteEndObject();
                }
                writer.WriteEndObject();
            }
            writer.WriteEndArray();

            if (history)
                RouterSlotHistory.WriteCombined(writer, pages.Select(page => (
                    RouterJson.Text(page.Project, "name"), RouterJson.Field(page.Metadata, "slotDetails"))).ToArray());

            writer.WriteStartArray("groups");
            writer.WriteEndArray();

            writer.WriteEndObject();
        }
        using var document = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
        JsonElement? projectHistory = null;
        if (keepProject is not null)
        {
            foreach (var page in pages)
            {
                if (RouterJson.Text(page.Project, "key") != keepProject) continue;
                var rows = RouterJson.Field(page.Metadata, "items");
                if (rows.ValueKind == JsonValueKind.Array && rows.GetArrayLength() == Math.Min(limit, page.Total)
                    && RouterJson.Integer(page.Metadata, "offset") == 0)
                    projectHistory = RouterSlotHistory.WithoutRanges(page.Metadata);
                break;
            }
        }
        return (document.RootElement.Clone(), projectHistory);
    }

    // Linear O(N) prefix reader for interleaved mixed-history deep pagination: reads each project's
    // chunks once sequentially up to `target` while checking per-project total & duplicate-ID consistency.
    private async Task<(List<JsonElement> Rows, bool Consistent)> ReadDirectHistoryPrefixAsync(
        string projectKey, string kind, string outcome, string day, string query, int target, CancellationToken token)
    {
        if (target <= 0) return ([], true);
        if (projectKey != AllProjects)
        {
            Project(projectKey);
            var effectiveOutcome = outcome;
            if (effectiveOutcome == "finished")
            {
                var catalog = await ProjectCatalogAsync(token).ConfigureAwait(false);
                var entry = catalog.EnumerateArray().FirstOrDefault(row => RouterJson.Text(row, "key") == projectKey);
                effectiveOutcome = HistoryOutcome(entry, effectiveOutcome);
            }
            var singleRows = new List<JsonElement>(Math.Min(target, 100));
            var seenIds = new HashSet<string>(StringComparer.Ordinal);
            var total = int.MaxValue;
            while (singleRows.Count < target && singleRows.Count < total)
            {
                token.ThrowIfCancellationRequested();
                var size = Math.Min(100, target - singleRows.Count);
                var page = await ProjectHistoryAsync(projectKey, kind, effectiveOutcome, day, query, singleRows.Count, size, token, slotDetails: false).ConfigureAwait(false);
                if (RouterJson.Integer(page, "offset") != singleRows.Count) return ([], false);
                var pageTotal = RouterJson.Integer(page, "total");
                if (singleRows.Count == 0) total = pageTotal;
                else if (pageTotal != total) return ([], false);
                var rows = RouterJson.Rows(page, "items").ToArray();
                if (rows.Length == 0) return (singleRows, singleRows.Count >= total);
                foreach (var r in rows)
                {
                    var id = RouterJson.Text(r, "id");
                    if (id.Length > 0 && !seenIds.Add(id)) return ([], false);
                }
                singleRows.AddRange(rows);
            }
            return (singleRows, true);
        }

        var projects = await ProjectCatalogAsync(token).ConfigureAwait(false);
        var candidateProjects = projects.EnumerateArray().Where(ProjectMayHaveHistory).ToArray();
        if (candidateProjects.Length == 0) return ([], true);
        var perProject = await MapProjectsAsync(candidateProjects, async project =>
        {
            var key = RouterJson.Text(project, "key");
            var prefix = new List<JsonElement>();
            var seenIds = new HashSet<string>(StringComparer.Ordinal);
            var total = int.MaxValue;
            while (prefix.Count < target && prefix.Count < total)
            {
                token.ThrowIfCancellationRequested();
                var size = Math.Min(100, target - prefix.Count);
                var page = await ProjectHistoryAsync(key, kind, HistoryOutcome(project, outcome), day, query, prefix.Count, size, token, slotDetails: false).ConfigureAwait(false);
                if (RouterJson.Integer(page, "offset") != prefix.Count) return (Project: project, Rows: new List<JsonElement>(), Consistent: false);
                var pageTotal = RouterJson.Integer(page, "total");
                if (prefix.Count == 0) total = pageTotal;
                else if (pageTotal != total) return (Project: project, Rows: new List<JsonElement>(), Consistent: false);
                var rows = RouterJson.Rows(page, "items").ToArray();
                if (rows.Length == 0) return (Project: project, Rows: prefix, Consistent: prefix.Count >= total);
                foreach (var r in rows)
                {
                    var id = RouterJson.Text(r, "id");
                    if (id.Length > 0 && !seenIds.Add(id)) return (Project: project, Rows: new List<JsonElement>(), Consistent: false);
                }
                prefix.AddRange(rows);
            }
            return (Project: project, Rows: prefix, Consistent: true);
        }, token).ConfigureAwait(false);
        if (perProject.Any(p => !p.Consistent)) return ([], false);

        var ordered = perProject.SelectMany(page =>
        {
            var pKey = RouterJson.Text(page.Project, "key");
            var pName = RouterJson.Text(page.Project, "name");
            return page.Rows.Select(row => (
                ProjectKey: pKey,
                ProjectName: pName,
                Row: row,
                CreatedAt: DateTimeOffset.TryParse(
                    RouterJson.HistoryCreatedLocal(row),
                    CultureInfo.InvariantCulture,
                    DateTimeStyles.None,
                    out var at)
                    ? at
                    : DateTimeOffset.MinValue,
                Id: RouterJson.Text(row, "id")));
        })
        .OrderByDescending(entry => entry.CreatedAt)
        .ThenBy(entry => entry.Id, StringComparer.Ordinal)
        .Take(target);

        var result = new List<JsonElement>(Math.Min(target, 256));
        using var buffer = new MemoryStream(16384);
        foreach (var entry in ordered)
        {
            buffer.SetLength(0);
            using (var writer = new Utf8JsonWriter(buffer))
            {
                writer.WriteStartObject();
                if (entry.Row.ValueKind == JsonValueKind.Object)
                {
                    foreach (var prop in entry.Row.EnumerateObject())
                    {
                        if (prop.Name is "projectKey" or "projectName" or "task") continue;
                        prop.WriteTo(writer);
                    }
                }
                writer.WriteString("projectKey", entry.ProjectKey);
                writer.WriteString("projectName", entry.ProjectName);
                writer.WriteString("task", entry.ProjectName + " · " + RouterJson.HistoryTask(entry.Row));
                writer.WriteEndObject();
            }
            using var doc = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
            result.Add(doc.RootElement.Clone());
        }
        return (result, true);
    }

    private static JsonElement Element(JsonNode node)
    {
        using var document = JsonDocument.Parse(node.ToJsonString());
        return document.RootElement.Clone();
    }

    private static async Task<T[]> MapProjectsAsync<T>(JsonElement[] projects, Func<JsonElement, Task<T>> read, CancellationToken token)
    {
        using var gate = new SemaphoreSlim(6);
        return await Task.WhenAll(projects.Select(async project =>
        {
            await gate.WaitAsync(token).ConfigureAwait(false);
            try { return await read(project).ConfigureAwait(false); }
            finally { gate.Release(); }
        })).ConfigureAwait(false);
    }
}
