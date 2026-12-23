using System.Net;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ZGSTokenBar.Plugin.Router;

/// <summary>The Router owns every state and control decision; this adapter only transports bounded messages.</summary>
public sealed partial class RouterMonitorClient : IDisposable
{
    public static readonly Uri Address = new("http://127.0.0.1:18761/");
    private readonly HttpClient _http;
    public RouterMonitorClient(HttpMessageHandler? handler = null)
    {
        _http = new(handler ?? new HttpClientHandler { AllowAutoRedirect = false, UseProxy = false })
        { BaseAddress = Address, Timeout = TimeSpan.FromSeconds(15) };
    }

    private static readonly TimeSpan VerifyOverviewTimeout = TimeSpan.FromSeconds(5);

    internal static bool IsHistoryRoute(string route) =>
        route == "api/history"
        || route.StartsWith("api/history?", StringComparison.Ordinal)
        || route == "api/verify/history"
        || route.StartsWith("api/verify/history?", StringComparison.Ordinal);

    internal static TimeSpan RouteTimeout(string route) => TimeSpan.FromSeconds(IsHistoryRoute(route) ? 12 : 8);

    internal static int RouteMaxBytes(string route) => (IsHistoryRoute(route) ? 2 : 1) * 1024 * 1024;

    public Task<JsonElement> ReadAsync(string route, CancellationToken cancellationToken = default)
    {
        var history = IsHistoryRoute(route);
        return ReadAsync(route, RouteTimeout(route), history, cancellationToken);
    }

    private async Task<JsonElement> ReadAsync(string route, TimeSpan timeout, bool history, CancellationToken cancellationToken)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        deadline.CancelAfter(timeout);
        cancellationToken = deadline.Token;
        if (!route.StartsWith("api/", StringComparison.Ordinal) && route != "health")
            throw new ArgumentException("Use a fixed monitor route.", nameof(route));
        using var request = new HttpRequestMessage(HttpMethod.Get, route);
        using var response = await _http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken).ConfigureAwait(false);
        var bytes = await ReadBodyAsync(response, (history ? 2 : 1) * 1024 * 1024, cancellationToken).ConfigureAwait(false);
        if (!response.IsSuccessStatusCode)
            throw RouterMonitorHttpException.From(response.StatusCode, bytes);
        using var json = JsonDocument.Parse(bytes, new JsonDocumentOptions { MaxDepth = 32 });
        return json.RootElement.Clone();
    }

    public static bool HasCapability(JsonElement health, string capability) =>
        RouterJson.Rows(health, "capabilities").Any(item =>
            item.ValueKind == JsonValueKind.String
            && string.Equals(item.GetString(), capability, StringComparison.Ordinal));

    public Task<JsonElement> ReadVerifyOverviewAsync(CancellationToken cancellationToken = default) =>
        ReadAsync("api/verify/overview", cancellationToken);

    public async Task<(VerifyFetchOutcome Outcome, JsonElement? Payload)> TryReadVerifyOverviewResultAsync(CancellationToken cancellationToken = default)
    {
        try
        {
            var payload = await ReadAsync("api/verify/overview", VerifyOverviewTimeout, history: false, cancellationToken).ConfigureAwait(false);
            if (payload.ValueKind != JsonValueKind.Object)
                return (VerifyFetchOutcome.TransientFailure, null);
            if (VerifyQueue.IsExplicitlyNotConfigured(payload))
                return (VerifyFetchOutcome.NotConfigured, payload);
            return VerifyQueue.HasValidStructure(payload)
                ? (VerifyFetchOutcome.Ok, payload)
                : (VerifyFetchOutcome.TransientFailure, payload);
        }
        catch (Exception error) when (!cancellationToken.IsCancellationRequested
            && error is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException)
        {
            return (VerifyFetchOutcome.TransientFailure, null);
        }
    }

    public async Task<JsonElement?> TryReadVerifyOverviewAsync(CancellationToken cancellationToken = default)
    {
        var (_, payload) = await TryReadVerifyOverviewResultAsync(cancellationToken).ConfigureAwait(false);
        return payload;
    }

    public async Task<RouterSnapshot> SnapshotAsync(string? projectKey = null, CancellationToken cancellationToken = default,
        bool aggregateQueuedCount = false, string? includeProjectKey = null)
    {
        var health = await ReadAsync("health", cancellationToken).ConfigureAwait(false);
        if (RouterJson.Integer(health, "apiVersion") != 1 || RouterJson.Text(health, "instanceId").Length != 32)
            throw new RouterCompatibilityException();
        var instanceId = RouterJson.Text(health, "instanceId");
        var supportsVerify = HasCapability(health, "verify-overview");
        var supportsVerifyHistory = HasCapability(health, "verify-history");

        using var verifyCts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        var verifyTask = supportsVerify
            ? TryReadVerifyOverviewResultAsync(verifyCts.Token)
            : Task.FromResult((VerifyFetchOutcome.NotSupported, (JsonElement?)null));

        JsonElement projects;
        try
        {
            projects = await ReadAsync("api/projects", cancellationToken).ConfigureAwait(false);
            if (projects.ValueKind != JsonValueKind.Array || projects.GetArrayLength() > 128)
                throw new InvalidDataException("Invalid project catalog.");
        }
        catch
        {
            verifyCts.Cancel();
            try { await verifyTask.ConfigureAwait(false); }
            catch (OperationCanceledException) { }
            throw;
        }

        _allCatalog = new(projects, DateTimeOffset.UtcNow);
        if (projectKey == AllProjects)
            return await AllSnapshotAsync(instanceId, projects, supportsVerify, supportsVerifyHistory, verifyTask, verifyCts, cancellationToken, includeProjectKey).ConfigureAwait(false);

        var selected = projects.EnumerateArray().FirstOrDefault(row => RouterJson.Text(row, "key") == projectKey);
        if (selected.ValueKind == JsonValueKind.Undefined)
            selected = projects.EnumerateArray().FirstOrDefault(row => RouterJson.Integer(row, "pending") > 0);
        if (selected.ValueKind == JsonValueKind.Undefined)
            selected = projects.EnumerateArray().FirstOrDefault(row => RouterJson.Text(row, "windowPhase").Length > 0);
        if (selected.ValueKind == JsonValueKind.Undefined) selected = projects.EnumerateArray().FirstOrDefault();
        if (selected.ValueKind == JsonValueKind.Undefined)
        {
            verifyCts.Cancel();
            try { await verifyTask.ConfigureAwait(false); }
            catch (OperationCanceledException) { }
            throw new InvalidDataException("No registered projects.");
        }
        var key = RouterJson.Text(selected, "key");
        JsonElement view;
        try
        {
            view = await ProjectViewAsync(key, cancellationToken).ConfigureAwait(false);
        }
        catch
        {
            verifyCts.Cancel();
            try { await verifyTask.ConfigureAwait(false); }
            catch (OperationCanceledException) { }
            throw;
        }
        var (verifyOutcome, verifyPayload) = await verifyTask.ConfigureAwait(false);
        var snapshot = new RouterSnapshot(instanceId, key, projects, view, DateTimeOffset.UtcNow)
        {
            SupportsVerifyOverview = supportsVerify,
            SupportsVerifyHistory = supportsVerifyHistory,
            VerifyFetchOutcome = verifyOutcome,
            VerifyOverview = verifyPayload,
        };
        if (!aggregateQueuedCount) return snapshot;
        // Pending includes running/blocked work; only each public view's queuedCount is a queue total.
        var seenOtherKeys = new HashSet<string>(StringComparer.Ordinal) { key };
        var otherRows = projects.EnumerateArray()
            .Where(ProjectMayHaveQueue)
            .Where(row =>
            {
                var other = RouterJson.Text(row, "key");
                return RouterJson.IsHex(other, 64) && seenOtherKeys.Add(other);
            })
            .ToArray();
        var otherViews = await MapProjectsAsync(otherRows, row => ProjectViewAsync(RouterJson.Text(row, "key"), cancellationToken), cancellationToken)
            .ConfigureAwait(false);
        return snapshot with
        {
            QueuedCount = snapshot.QueuedCount + otherViews.Sum(other => RouterJson.Integer(other, "queuedCount")),
            QueueObservedAt = otherViews.Select(other => RouterJson.Number(other, "observedAt"))
                .Append(RouterJson.Number(view, "observedAt")).Min(),
        };
    }

    private async Task<JsonElement> ProjectViewAsync(string key, CancellationToken cancellationToken)
    {
        if (!RouterJson.IsHex(key, 64)) throw new InvalidDataException("Invalid project identity.");
        var view = await ReadAsync("api/view?project=" + key, cancellationToken).ConfigureAwait(false);
        if (RouterJson.Text(view, "projectKey") != key || RouterJson.Number(view, "observedAt") is not { } observed
            || observed > DateTimeOffset.UtcNow.ToUnixTimeSeconds() + 5)
            throw new InvalidDataException("Invalid observation binding.");
        return view;
    }

    public Task<JsonElement> QueueAsync(string project, int offset, CancellationToken cancellationToken = default, int limit = 20) =>
        project == AllProjects ? AllPageAsync(false, "all", "finished", "all", "", offset, PageLimit(limit), cancellationToken)
            : ReadAsync($"api/queue?project={Project(project)}&offset={Math.Max(0, offset)}&limit={PageLimit(limit)}", cancellationToken);

    public Task<JsonElement> HistoryAsync(string project, string kind, string outcome, string day, string query,
        int offset, CancellationToken cancellationToken = default, int limit = 25) =>
        project == AllProjects ? AllPageAsync(true, kind, outcome, day, query, offset, PageLimit(limit), cancellationToken)
            : SingleProjectHistoryAsync(project, kind, outcome, day, query, offset, limit, cancellationToken);

    private async Task<JsonElement> SingleProjectHistoryAsync(string project, string kind, string outcome, string day, string query,
        int offset, int limit, CancellationToken token)
    {
        Project(project);
        if (outcome == "finished")
        {
            var projects = await ProjectCatalogAsync(token).ConfigureAwait(false);
            var entry = projects.EnumerateArray().FirstOrDefault(row => RouterJson.Text(row, "key") == project);
            outcome = HistoryOutcome(entry, outcome);
        }
        var page = await ProjectHistoryAsync(project, kind, outcome, day, query, offset, limit, token, slotDetails: true).ConfigureAwait(false);
        return RouterSlotHistory.WithoutRanges(page);
    }

    // Direct Core stores only terminal requests in history. Older monitors also return pending rows for "all".
    private static string HistoryOutcome(JsonElement project, string outcome) =>
        outcome == "finished" && RouterJson.Text(project, "engine") == "direct-core" ? "all" : outcome;

    private Task<JsonElement> ProjectHistoryAsync(string project, string kind, string outcome, string day, string query,
        int offset, int limit, CancellationToken token, bool slotDetails) =>
        ReadAsync($"api/history?project={Project(project)}&category={Escape(kind)}&outcome={Escape(outcome)}"
            + $"&day={Escape(day)}&query={Escape(query.Length > 160 ? query[..160] : query)}&offset={Math.Max(0, offset)}&limit={PageLimit(limit)}"
            + (slotDetails ? "&slot_details=true" : ""), token);

    public async Task<string> ExportAsync(string project, CancellationToken cancellationToken = default)
    {
        using var response = await _http.GetAsync("api/export?project=" + Project(project), HttpCompletionOption.ResponseHeadersRead, cancellationToken).ConfigureAwait(false);
        var bytes = await ReadBodyAsync(response, 16 * 1024 * 1024, cancellationToken).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();
        return Encoding.UTF8.GetString(bytes);
    }

    // No retries: even a timeout may have registered the original control intent.
    public async Task<JsonElement> ControlAsync(RouterSnapshot snapshot, string requestId, string action,
        string? queueVersion = null, int? position = null, string? nativeStop = null, bool queuedOnly = false,
        CancellationToken cancellationToken = default)
    {
        if (!snapshot.IsFresh(DateTimeOffset.UtcNow) || !RouterJson.IsHex(requestId, 32))
            throw new InvalidOperationException("数据已过期，请刷新原请求。");
        var body = new JsonObject
        {
            ["instanceId"] = snapshot.InstanceId, ["project"] = Project(snapshot.ProjectKey),
            ["requestId"] = requestId, ["action"] = action, ["queueVersion"] = queueVersion,
            ["position"] = position, ["nativeStop"] = nativeStop, ["queuedOnly"] = queuedOnly,
            ["intentId"] = Guid.NewGuid().ToString("N"), ["issuedAt"] = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() / 1000d,
        };
        using var request = new HttpRequestMessage(HttpMethod.Post, "api/control");
        request.Headers.Add("X-Router-Control", "1");
        request.Content = new StringContent(body.ToJsonString(), Encoding.UTF8, "application/json");
        using var response = await _http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken).ConfigureAwait(false);
        var bytes = await ReadBodyAsync(response, 1024 * 1024, cancellationToken).ConfigureAwait(false);
        using var json = JsonDocument.Parse(bytes);
        var value = json.RootElement.Clone();
        if (!response.IsSuccessStatusCode || !RouterJson.Boolean(value, "ok"))
            throw new InvalidOperationException(RouterJson.Text(value, "error", "控制结果未确认，请刷新原请求；不会自动重试。"));
        if (RouterJson.Text(value, "requestId") != requestId) throw new InvalidDataException("Control receipt identity changed.");
        return value;
    }

    private static async Task<byte[]> ReadBodyAsync(HttpResponseMessage response, int maximum, CancellationToken cancellationToken)
    {
        if (response.Content.Headers.ContentLength > maximum) throw new InvalidDataException("Monitor response exceeds its bound.");
        if (response.StatusCode is >= HttpStatusCode.MultipleChoices and < HttpStatusCode.BadRequest)
            throw new InvalidDataException("Monitor redirects are not accepted.");
        await using var input = await response.Content.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
        using var output = new MemoryStream();
        var buffer = new byte[32768];
        int count;
        while ((count = await input.ReadAsync(buffer, cancellationToken).ConfigureAwait(false)) != 0)
        {
            if (output.Length + count > maximum) throw new InvalidDataException("Monitor response exceeds its bound.");
            output.Write(buffer, 0, count);
        }
        return output.ToArray();
    }
    private static string Project(string key) => RouterJson.IsHex(key, 64) ? key : throw new ArgumentException("Select a registered project.");
    private static int PageLimit(int limit) => limit is >= 1 and <= 100 ? limit : throw new ArgumentOutOfRangeException(nameof(limit));
    private static string Escape(string value) => Uri.EscapeDataString(value);
    public void Dispose() => _http.Dispose();
}

public sealed class RouterCompatibilityException : Exception
{
    public RouterCompatibilityException() : base("Router 监视接口需要更新，原任务继续运行。") { }
}

public sealed class RouterMonitorHttpException : HttpRequestException
{
    private RouterMonitorHttpException(HttpStatusCode statusCode, string error)
        : base($"Router monitor returned {(int)statusCode}: {error}")
    {
        HttpStatus = statusCode;
        Error = error;
    }

    public HttpStatusCode HttpStatus { get; }
    public string Error { get; }
    public bool IsLocalDataUnavailable => HttpStatus == HttpStatusCode.ServiceUnavailable
        && (Error is "Local projects unavailable" or "Local queue unavailable");
    public string UserMessage => IsLocalDataUnavailable
        ? "Router 监视进程在线，但本地队列数据暂不可用；原任务继续运行。"
        : Message;

    public static RouterMonitorHttpException From(HttpStatusCode statusCode, byte[] body)
    {
        var error = "监视接口暂不可用";
        try
        {
            using var json = JsonDocument.Parse(body, new JsonDocumentOptions { MaxDepth = 8 });
            if (json.RootElement.ValueKind == JsonValueKind.Object
                && json.RootElement.TryGetProperty("error", out var value)
                && value.ValueKind == JsonValueKind.String
                && !string.IsNullOrWhiteSpace(value.GetString()))
                error = value.GetString()!;
        }
        catch (JsonException) { }
        return new(statusCode, error);
    }
}

public sealed record RouterActiveProject(string Name, JsonElement View);

public sealed record RouterSnapshot(string InstanceId, string ProjectKey, JsonElement Projects, JsonElement View, DateTimeOffset ReceivedAt)
{
    public int QueuedCount { get; init; } = RouterJson.Integer(View, "queuedCount");
    // Only observations from this one poll may be reused to select a project.
    public IReadOnlyDictionary<string, JsonElement> ProjectViews { get; init; } = new Dictionary<string, JsonElement>();
    public int WaitingFor(string key) => ProjectViews.TryGetValue(key, out var row) ? RouterJson.Integer(row, "queuedCount") : 0;

    public RouterSnapshot? ForProject(string key)
    {
        if (key == ProjectKey) return this;
        if (!ProjectViews.TryGetValue(key, out var row) || RouterJson.Text(row, "projectKey") != key) return null;
        return this with { ProjectKey = key, View = row, QueuedCount = RouterJson.Integer(row, "queuedCount") };
    }
    public double? QueueObservedAt { get; init; }
    public IReadOnlyList<RouterActiveProject> ActiveProjects { get; init; } = [];
    public bool SupportsVerifyOverview { get; init; }
    public bool SupportsVerifyHistory { get; init; }
    public VerifyFetchOutcome VerifyFetchOutcome { get; init; } = VerifyFetchOutcome.NotSupported;
    public JsonElement? VerifyOverview { get; init; }
    public bool HasIncompleteCatalog { get; init; }
    public VerifyFetchOutcome EffectiveVerifyOutcome =>
        !SupportsVerifyOverview
            ? VerifyFetchOutcome.NotSupported
            : VerifyFetchOutcome == VerifyFetchOutcome.NotConfigured
                ? VerifyFetchOutcome.NotConfigured
                : VerifyFetchOutcome == VerifyFetchOutcome.TransientFailure
                    ? VerifyFetchOutcome.TransientFailure
                    : VerifyQueue.IsExplicitlyNotConfigured(VerifyOverview)
                        ? VerifyFetchOutcome.NotConfigured
                        : VerifyQueue.HasValidStructure(VerifyOverview)
                            ? VerifyFetchOutcome.Ok
                            : VerifyFetchOutcome.TransientFailure;
    public bool IsFresh(DateTimeOffset now) => !HasIncompleteCatalog
        && now >= ReceivedAt && now - ReceivedAt < TimeSpan.FromSeconds(10)
        && (QueueObservedAt ?? RouterJson.Number(View, "observedAt")) is { } observed
        && now.ToUnixTimeMilliseconds() / 1000d - observed is >= -5 and < 10;
}

public static class RouterJson
{
    public static string HistoryCreatedLocal(JsonElement row)
    {
        var local = Text(row, "createdLocal");
        if (local.Length != 0 || Number(row, "createdAt") is not { } seconds || seconds is < 0 or >= 253402300800)
            return local;
        return DateTimeOffset.FromUnixTimeMilliseconds((long)(seconds * 1000)).ToLocalTime().ToString("O");
    }

    public static string HistoryTask(JsonElement row) => Text(row, "task", Text(row, "mode", Text(row, "kind")));

    public static JsonElement Field(JsonElement value, string name) => value.ValueKind == JsonValueKind.Object && value.TryGetProperty(name, out var result) ? result : default;
    public static string Text(JsonElement value, string name, string fallback = "") => Field(value, name) is { ValueKind: JsonValueKind.String } text ? text.GetString() ?? fallback : fallback;
    public static double? Number(JsonElement value, string name) => Field(value, name).TryNumber();
    public static int Integer(JsonElement value, string name) => (int)(Number(value, name) ?? 0);
    public static bool Boolean(JsonElement value, string name) => Field(value, name).ValueKind == JsonValueKind.True;
    public static IEnumerable<JsonElement> Rows(JsonElement value, string name) => Field(value, name) is { ValueKind: JsonValueKind.Array } rows ? rows.EnumerateArray() : [];
    public static bool IsHex(string value, int length) => value.Length == length && value.All(c => c is >= '0' and <= '9' or >= 'a' and <= 'f');
    private static double? TryNumber(this JsonElement value) => value.ValueKind == JsonValueKind.Number && value.TryGetDouble(out var number) && double.IsFinite(number) ? number : null;
}
