using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace ZGSTokenBar.App;

internal sealed record IntakeProject(string Key, string Title)
{
    public override string ToString() => Title == Key ? Key : $"{Title} · {Key}";
}

internal sealed record IntakeAccess(string Subject, string Revision, DateTimeOffset? ExpiresAt,
    IReadOnlyList<IntakeProject> Projects)
{
    internal bool SameSession(IntakeAccess other) =>
        Subject == other.Subject && Revision == other.Revision;
}

internal sealed record IntakeItem(Guid Id, string Number, string Project, string Title, string Status,
    string Phase, bool Blocked, DateTimeOffset? UpdatedAt, Guid? Thread, string EvidenceMode)
{
    internal IntakeTriageRecord? Triage { get; init; }
}
internal sealed record IntakeTriageRecord(string Result, string Summary);
internal sealed record IntakeTriagePage(IReadOnlyList<IntakeItem> Records, int? NextOffset);
internal sealed record IntakeTransition(DateTimeOffset? Timestamp, string Command, string Status);
internal sealed record IntakeDiagnosticEvent(DateTimeOffset? Timestamp, string Name, string Phase, string Outcome, string Error);
internal sealed record IntakeDiagnostics(string Status, int FactCount, bool HasMore,
    IReadOnlyList<IntakeDiagnosticEvent> Events);
internal sealed record IntakeEvidenceRequest(string ItemId, string Number, string Question);
internal sealed record IntakeGatewaySummary(
    int ProcessingCount,
    int PendingTriage,
    int QueuedExecution,
    int RunningExecution,
    int Blocked,
    int PendingAcceptance,
    DateTimeOffset ObservedAt);
internal sealed record IntakeGatewayOverview(IntakeGatewaySummary Summary, string Revision,
    IReadOnlyList<IntakeItem> Items, int ReadyNodes, int VisibleNodes);
internal enum IntakeItemsView { Overview, Recent, Triage, Pending, Running, History }

internal sealed class IntakeReadException(string code) : Exception(code)
{
    internal string Code { get; } = code;
}

internal sealed class IntakeObserverClient
{
    private const int RecentLimit = 16;
    internal const int TriagePageSize = 24;
    internal const int HistoryLimit = 60;
    private const int BodyLimit = 4 * 1024 * 1024;
    private static readonly Regex ProjectKey = new(@"\A[A-Za-z0-9][A-Za-z0-9_-]{0,63}\z", RegexOptions.CultureInvariant);
    private static readonly Regex ItemNumber = new(@"\A[A-Za-z][A-Za-z0-9_-]{0,15}-[1-9][0-9]{0,11}\z", RegexOptions.CultureInvariant);
    private readonly Func<IReadOnlyList<string>, CancellationToken, Task<JsonElement>> _read;

    internal IntakeObserverClient() : this(ReadInstalledAsync) { }

    internal IntakeObserverClient(Func<IReadOnlyList<string>, CancellationToken, Task<JsonElement>> read) => _read = read;

    internal static bool IsReference(string value) => Guid.TryParseExact(value, "D", out _) || ItemNumber.IsMatch(value);

    internal Uri? WorkItemLink(Guid id)
    {
        // The organization chooses its web origin locally; the public binary
        // contains no organization hostname. Only this fixed UI route opens.
        var configured = Environment.GetEnvironmentVariable("ZGSTOKENBAR_WORKFLOW_WEB_ORIGIN");
        return Uri.TryCreate(configured, UriKind.Absolute, out var origin)
            && origin.Scheme == Uri.UriSchemeHttps && origin.UserInfo.Length == 0
            && origin.AbsolutePath == "/" && origin.Query.Length == 0 && origin.Fragment.Length == 0
            ? new Uri(origin, "/#/tasks?work_item_id=" + id.ToString("D")) : null;
    }

    internal async Task<IntakeAccess> AccessAsync(CancellationToken token)
    {
        var value = await _read(["whoami"], token).ConfigureAwait(false);
        var subject = Text(value, "subject");
        var revision = Text(value, "authorization_revision");
        if (subject.Length == 0 || revision.Length == 0) throw new IntakeReadException("invalid");
        var access = Rows(value, "project_access")
            .Where(row => Rows(row, "capabilities").Any(x => x.ValueKind == JsonValueKind.String && x.GetString() == "work_item.read"))
            .Select(row => Text(row, "project_key")).Where(key => ProjectKey.IsMatch(key))
            .Distinct(StringComparer.Ordinal).ToArray();
        var titles = Rows(value, "projects").Where(row => access.Contains(Text(row, "project_key")))
            .GroupBy(row => Text(row, "project_key"), StringComparer.Ordinal)
            .ToDictionary(group => group.Key, group => Text(group.First(), "title", 80), StringComparer.Ordinal);
        return new(subject, revision, Time(value, "expires_at"), access.Select(key => new IntakeProject(key,
            titles.GetValueOrDefault(key) is { Length: > 0 } title ? title : key)).ToArray());
    }

    internal async Task<IntakeGatewayOverview> OverviewAsync(string? project, CancellationToken token)
    {
        var args = new List<string> { "api", "GET", "/work-items/intake-overview", "--query", $"limit={RecentLimit}" };
        if (project is not null)
        {
            if (!ProjectKey.IsMatch(project)) throw new IntakeReadException("invalid");
            args.AddRange(["--query", "project_key=" + project]);
        }
        var value = await _read(args, token).ConfigureAwait(false);
        var counts = Field(value, "counts");
        var items = Field(value, "active_items");
        var nodes = Field(value, "nodes");
        var revision = Text(value, "authorization_revision");
        if (Field(value, "schema_version") is not { ValueKind: JsonValueKind.Number } schema || !schema.TryGetInt32(out var version) || version != 1
            || Time(value, "observed_at_ms") is not { } observed || revision.Length == 0
            || items.ValueKind != JsonValueKind.Array || nodes.ValueKind != JsonValueKind.Array)
            throw new IntakeReadException("invalid");
        int Count(string key) => Field(counts, key) is { ValueKind: JsonValueKind.Number } field
            && field.TryGetInt32(out var count) && count >= 0 ? count : throw new IntakeReadException("invalid");
        var summary = new IntakeGatewaySummary(Count("processing_count"), Count("pending_triage"), Count("queued_execution"),
            Count("running_execution"), Count("blocked"), Count("pending_acceptance"), observed);
        var ready = nodes.EnumerateArray().Count(node => Text(node, "freshness") == "live"
            && Field(node, "dispatch_ready").ValueKind == JsonValueKind.True);
        return new(summary, revision, items.EnumerateArray().Take(RecentLimit).Select(ParseItem).ToArray(), ready, nodes.GetArrayLength());
    }

    // Older Gateways have no unified overview route. Use their counts only when that route is absent.
    internal async Task<IntakeGatewaySummary> LegacySummaryAsync(CancellationToken token)
    {
        var value = await _read(["counts"], token).ConfigureAwait(false);
        if (value.ValueKind != JsonValueKind.Object) throw new IntakeReadException("invalid");
        var seenKnownField = false;
        var pendingTriage = NonNegativeInt(value, "pending_triage", ref seenKnownField);
        var queuedExecution = NonNegativeInt(value, "queued_execution", ref seenKnownField);
        var runningExecution = NonNegativeInt(value, "running_execution", ref seenKnownField);
        var waitingExecution = NonNegativeInt(value, "resource_waiting_execution", ref seenKnownField);
        var reconcilingExecution = NonNegativeInt(value, "reconciling_execution", ref seenKnownField);
        var blocked = NonNegativeInt(value, "blocked", ref seenKnownField);
        var pendingAcceptance = NonNegativeInt(value, "pending_acceptance", ref seenKnownField);
        if (!seenKnownField && Field(value, "total").ValueKind == JsonValueKind.Undefined)
            throw new IntakeReadException("invalid");
        var processing = pendingTriage + queuedExecution + runningExecution + waitingExecution + reconcilingExecution;
        return new(processing, pendingTriage, queuedExecution, runningExecution, blocked, pendingAcceptance, DateTimeOffset.UtcNow);
    }

    private static int NonNegativeInt(JsonElement value, string key, ref bool seenKnownField)
    {
        var field = Field(value, key);
        if (field.ValueKind == JsonValueKind.Undefined) return 0;
        seenKnownField = true;
        if (field.ValueKind == JsonValueKind.Null) return 0;
        if (field.ValueKind != JsonValueKind.Number || !field.TryGetInt32(out var parsed) || parsed < 0 || parsed > 100_000)
            throw new IntakeReadException("invalid");
        return parsed;
    }

    internal async Task<IReadOnlyList<IntakeItem>> RecentAsync(string project, bool blocked, CancellationToken token)
        => await ItemsAsync(project, IntakeItemsView.Recent, blocked, token);

    private async Task<IReadOnlyList<IntakeItem>> ItemsAsync(string project, IntakeItemsView view, bool blocked, CancellationToken token)
    {
        if (!ProjectKey.IsMatch(project)) throw new IntakeReadException("invalid");
        var args = new List<string> { "list", "--project-key", project, "--limit",
            RecentLimit.ToString(CultureInfo.InvariantCulture), "--sort", "updated_desc" };
        if (blocked) args.Add("--blocked");
        if (view == IntakeItemsView.Triage) args.AddRange(["--status", "pending_triage"]);
        else if (view is IntakeItemsView.Pending or IntakeItemsView.Running)
            args.AddRange(["--execution", view == IntakeItemsView.Pending ? "pending" : "running"]);
        var value = await _read(args, token).ConfigureAwait(false);
        if (Field(value, "items").ValueKind != JsonValueKind.Array) throw new IntakeReadException("invalid");
        return Rows(value, "items").Take(RecentLimit).Select(ParseItem).Where(row => row.Project == project).ToArray();
    }

    internal async Task<IReadOnlyList<IntakeItem>> RecentAsync(IntakeAccess access, string? project, bool blocked, CancellationToken token)
        => await ItemsAsync(access, project, IntakeItemsView.Recent, blocked, token);

    internal async Task<IReadOnlyList<IntakeItem>> ItemsAsync(IntakeAccess access, string? project, IntakeItemsView view, bool blocked, CancellationToken token)
    {
        if (project is not null)
        {
            if (!access.Projects.Any(entry => entry.Key == project)) throw new IntakeReadException("denied");
            return await ItemsAsync(project, view, blocked, token);
        }
        using var gate = new SemaphoreSlim(4);
        var pages = await Task.WhenAll(access.Projects.Select(async entry =>
        {
            await gate.WaitAsync(token);
            try { return await ItemsAsync(entry.Key, view, blocked, token); }
            finally { gate.Release(); }
        }));
        return pages.SelectMany(page => page).DistinctBy(item => item.Id)
            .OrderByDescending(item => item.UpdatedAt).Take(RecentLimit).ToArray();
    }

    internal async Task<IntakeTriagePage> TriageRecordsAsync(IntakeAccess access, string? project, bool blocked,
        int offset, CancellationToken token)
    {
        if (offset < 0 || offset > int.MaxValue - TriagePageSize) throw new IntakeReadException("invalid");
        var args = new List<string> { "api", "GET", "/work-items", "--query", $"limit={TriagePageSize}",
            "--query", "offset=" + offset.ToString(CultureInfo.InvariantCulture), "--query", "sort=updated_desc" };
        if (project is not null)
        {
            if (!ProjectKey.IsMatch(project) || !access.Projects.Any(entry => entry.Key == project))
                throw new IntakeReadException("denied");
            args.AddRange(["--query", "project_key=" + project]);
        }
        if (blocked) args.AddRange(["--query", "blocked=true"]);
        var value = await _read(args, token).ConfigureAwait(false);
        var revision = Text(value, "authorization_revision");
        var items = Field(value, "items");
        var next = Field(value, "next_offset");
        if (revision.Length == 0 || items.ValueKind != JsonValueKind.Array || items.GetArrayLength() > TriagePageSize
            || (next.ValueKind != JsonValueKind.Null && (next.ValueKind != JsonValueKind.Number
                || !next.TryGetInt32(out var nextOffset) || nextOffset != offset + TriagePageSize)))
            throw new IntakeReadException("invalid");
        if (revision != access.Revision) throw new IntakeReadException("account_changed");
        var records = items.EnumerateArray().Select(ParseItem)
            .Where(item => item.Triage is not null && (project is null || item.Project == project)
                && access.Projects.Any(entry => entry.Key == item.Project))
            .DistinctBy(item => item.Id).ToArray();
        return new(records, next.ValueKind == JsonValueKind.Number ? next.GetInt32() : null);
    }

    internal async Task<IntakeItem> ItemAsync(string reference, CancellationToken token)
    {
        if (!IsReference(reference)) throw new IntakeReadException("reference");
        var value = await _read(["get", reference], token).ConfigureAwait(false);
        var item = ParseItem(Field(value, "item"));
        if (Guid.TryParseExact(reference, "D", out var id) ? item.Id != id
            : !string.Equals(item.Number, reference, StringComparison.OrdinalIgnoreCase))
            throw new IntakeReadException("invalid");
        return item;
    }

    internal async Task<IReadOnlyList<IntakeTransition>> HistoryAsync(Guid id, CancellationToken token)
    {
        var value = await _read(["history", id.ToString("D")], token).ConfigureAwait(false);
        if (Field(value, "transitions").ValueKind != JsonValueKind.Array) throw new IntakeReadException("invalid");
        return Rows(value, "transitions").Select(row => new IntakeTransition(
                Time(row, "created_at"), Text(row, "command", 64), Text(row, "to_status", 48)))
            .OrderByDescending(row => row.Timestamp).Take(HistoryLimit).ToArray();
    }

    internal async Task<IntakeDiagnostics> DiagnosticsAsync(Guid id, CancellationToken token)
    {
        var input = JsonSerializer.Serialize(new { selector = new { kind = "work_item", id, run_id = (string?)null }, cursor = (string?)null });
        var value = await _read(["plugin", "run", "logs.diagnostic-bundle", "--input", input], token).ConfigureAwait(false);
        var output = Field(value, "result");
        if (Field(value, "ok").ValueKind != JsonValueKind.True || output.ValueKind != JsonValueKind.Object)
            throw new IntakeReadException("unavailable");
        var query = Field(output, "query");
        if (!Guid.TryParseExact(Text(query, "work_item_id"), "D", out var observed) || observed != id)
            throw new IntakeReadException("invalid");
        var status = Text(output, "status", 20);
        if (status is not ("complete" or "partial" or "not_found")) throw new IntakeReadException("invalid");
        var events = Rows(output, "diagnostic_events").Where(row =>
                Guid.TryParseExact(Text(row, "work_item_id"), "D", out var eventId) && eventId == id)
            .Select(row => new IntakeDiagnosticEvent(Time(row, "timestamp"), Text(row, "event_name", 80),
                Text(row, "phase", 64), Text(row, "outcome", 64), Text(row, "error_code", 80)))
            .OrderByDescending(row => row.Timestamp).Take(40).ToArray();
        return new(status, Rows(output, "authoritative_facts").Count(),
            Field(output, "next_cursor").ValueKind == JsonValueKind.String, events);
    }

    private static IntakeItem ParseItem(JsonElement value)
    {
        var id = Text(value, "work_item_id");
        var project = Text(value, "project_key");
        if (!Guid.TryParseExact(id, "D", out var uuid) || !ProjectKey.IsMatch(project))
            throw new IntakeReadException("invalid");
        var execution = Field(value, "execution");
        var phase = Text(execution.ValueKind == JsonValueKind.Object ? execution : value, "phase", 48);
        var evidence = Field(value, "agent_evidence");
        if (evidence.ValueKind == JsonValueKind.String && evidence.GetString() is { Length: > 0 and <= 65_536 } encoded)
        {
            try { using var doc = JsonDocument.Parse(encoded); evidence = doc.RootElement.Clone(); }
            catch (JsonException) { evidence = default; }
        }
        Guid? thread = Guid.TryParseExact(Text(evidence, "thread_id"), "D", out var found) ? found : null;
        var mode = Text(evidence, "mode");
        if (mode is not ("verified_original_blocked_continuation" or "verified_original_gui_report_adoption")) mode = "";
        var status = Text(value, "status", 48);
        return new(uuid, Text(value, "work_item_number", 32), project, Text(value, "title", 160),
            status, phase, phase == "blocked" || Field(value, "blocked").ValueKind == JsonValueKind.True || Rows(value, "blocker_tags").Any(),
            Time(value, "updated_at"), thread, mode) { Triage = ParseTriage(value, status) };
    }

    private static IntakeTriageRecord? ParseTriage(JsonElement item, string status)
    {
        var triage = Field(item, "triage");
        var decision = Text(triage, "decision", 48);
        var note = Text(item, "triage_note", 500);
        if (Text(triage, "phase", 48) == "canceled") return new("canceled", note);
        if (decision.Length > 0)
        {
            var summary = Text(triage, "summary", 500);
            if (summary.Length == 0) summary = Text(triage, "human_reason", 500);
            return new(decision, summary.Length > 0 ? summary : note);
        }
        if (status == "screened_no_issue") return new("archived", note);
        return note.Length > 0 ? new("recorded", note) : null;
    }

    private static JsonElement Field(JsonElement value, string key) =>
        value.ValueKind == JsonValueKind.Object && value.TryGetProperty(key, out var field) ? field : default;

    private static IEnumerable<JsonElement> Rows(JsonElement value, string key)
    {
        var array = Field(value, key);
        return array.ValueKind == JsonValueKind.Array ? array.EnumerateArray() : [];
    }

    private static string Text(JsonElement value, string key, int limit = 256)
    {
        var field = Field(value, key);
        if (field.ValueKind != JsonValueKind.String || field.GetString() is not { } text) return "";
        var clean = string.Concat(text.Select(c => char.IsControl(c) || char.GetUnicodeCategory(c) == UnicodeCategory.Format ? ' ' : c)).Trim();
        return clean.Length <= limit ? clean : clean[..limit];
    }

    private static DateTimeOffset? Time(JsonElement value, string key)
    {
        var field = Field(value, key);
        if (field.ValueKind == JsonValueKind.Number && field.TryGetInt64(out var stamp)
            && stamp is > 0 and <= 253402300799999)
            return DateTimeOffset.FromUnixTimeMilliseconds(stamp);
        return field.ValueKind == JsonValueKind.String && field.TryGetDateTimeOffset(out var offset) ? offset : null;
    }

    private static async Task<JsonElement> ReadInstalledAsync(IReadOnlyList<string> command, CancellationToken token)
    {
        var (python, launcher) = Installation(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData));
        using var process = new Process
        {
            StartInfo = new(python)
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true,
                RedirectStandardError = true, WorkingDirectory = Path.GetDirectoryName(launcher)!,
            },
        };
        var timeout = command is ["api", "GET", "/work-items", ..] ? 24 : 12;
        foreach (var arg in new[] { "-E", "-s", "-X", "utf8", "-B", launcher, "--timeout", timeout.ToString(CultureInfo.InvariantCulture), "--json" }.Concat(command))
            process.StartInfo.ArgumentList.Add(arg);
        token.ThrowIfCancellationRequested();
        try { if (!process.Start()) throw new IntakeReadException("unavailable"); }
        catch (Win32Exception) { throw new IntakeReadException("unavailable"); }

        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(token);
        deadline.CancelAfter(TimeSpan.FromSeconds(timeout + 4));
        using var halt = deadline.Token.Register(() => Stop(process));
        try
        {
            // Drain both streams concurrently; either overflow cancels this owned CLI child.
            var output = ReadBytesAsync(process.StandardOutput.BaseStream, BodyLimit, deadline);
            var errors = ReadBytesAsync(process.StandardError.BaseStream, 8192, deadline);
            await Task.WhenAll(output, errors, process.WaitForExitAsync(deadline.Token)).ConfigureAwait(false);
            if (process.ExitCode != 0)
                throw new IntakeReadException(Reason(Encoding.UTF8.GetString(await errors.ConfigureAwait(false))));
            using var doc = JsonDocument.Parse(await output.ConfigureAwait(false));
            return doc.RootElement.Clone();
        }
        catch (OperationCanceledException) when (!token.IsCancellationRequested) { throw new IntakeReadException("unavailable"); }
        catch (JsonException) { throw new IntakeReadException("invalid"); }
        catch (IOException) { throw new IntakeReadException("unavailable"); }
    }

    internal static string Reason(string stderr)
    {
        if (stderr.Contains("permission denied", StringComparison.OrdinalIgnoreCase)
            || stderr.Contains("forbidden", StringComparison.OrdinalIgnoreCase)
            || stderr.Contains("403", StringComparison.Ordinal)
            || stderr.Contains("unauthorized", StringComparison.OrdinalIgnoreCase)) return "denied";
        if (stderr.Contains("auth login", StringComparison.OrdinalIgnoreCase)
            || stderr.Contains("401", StringComparison.Ordinal)
            || stderr.Contains("登录", StringComparison.Ordinal)) return "signed_out";
        if (stderr.Contains("not found", StringComparison.OrdinalIgnoreCase)
            || stderr.Contains("404", StringComparison.Ordinal)) return "not_found";
        if (stderr.Contains("project does not support work items", StringComparison.OrdinalIgnoreCase)) return "no_work_items";
        return "unavailable";
    }

    private static async Task<byte[]> ReadBytesAsync(Stream stream, int limit, CancellationTokenSource deadline)
    {
        using var bytes = new MemoryStream();
        var buffer = new byte[8192];
        while (await stream.ReadAsync(buffer, deadline.Token).ConfigureAwait(false) is var read && read != 0)
        {
            if (bytes.Length + read > limit)
            {
                deadline.Cancel();
                throw new IntakeReadException("invalid");
            }
            bytes.Write(buffer, 0, read);
        }
        return bytes.ToArray();
    }

    private static void Stop(Process process)
    {
        try { if (!process.HasExited) process.Kill(entireProcessTree: true); }
        catch (Exception error) when (error is InvalidOperationException or Win32Exception) { }
    }

    internal static (string Python, string Launcher) Installation(string localAppData)
    {
        if (!Path.IsPathFullyQualified(localAppData)) throw new IntakeReadException("not_installed");
        try
        {
            var root = Path.Combine(localAppData, "Zero OS", "cli");
            var currentPath = Path.Combine(root, "current.json");
            if (!File.Exists(currentPath)) throw new IntakeReadException("not_installed");
            using var current = ReadMetadata(currentPath);
            var selected = current.RootElement;
            var version = Text(selected, "version", 64);
            var sha = Text(selected, "source_commit", 64);
            if (Field(selected, "schema_version").GetInt32() != 2 || Text(selected, "product") != "zero-os-cli"
                || !Regex.IsMatch(version, @"\A[0-9]+\.[0-9]+\.[0-9]+(?:[-.][a-zA-Z0-9]+)*\z")
                || sha.Length != 40 || !sha.All(Uri.IsHexDigit))
                throw new IntakeReadException("install_invalid");
            var release = Path.Combine(root, "releases", version + "-" + sha[..12]);
            var python = Text(selected, "python_path", 1024);
            if (!string.Equals(Path.GetFullPath(Text(selected, "release_path", 1024)), release, StringComparison.OrdinalIgnoreCase)
                || !Path.IsPathFullyQualified(python) || !string.Equals(Path.GetFileName(python), "python.exe", StringComparison.OrdinalIgnoreCase)
                || !File.Exists(python))
                throw new IntakeReadException("install_invalid");
            using var manifest = ReadMetadata(Path.Combine(release, "cli-release.json"));
            const string entrypoint = "scripts/zgs_ops_launcher.py";
            var package = manifest.RootElement;
            if (Field(package, "schema_version").GetInt32() != 2 || Text(package, "version") != version
                || Text(package, "source_commit") != sha || Text(package, "entrypoint") != entrypoint
                || Text(package, "product") != "zero-os-cli" || Text(package, "platform") != "windows-x64")
                throw new IntakeReadException("install_invalid");
            var launcher = Path.Combine(release, "scripts", "zgs_ops_launcher.py");
            using var entry = File.OpenRead(launcher);
            if (entry.Length > 1_048_576 || !string.Equals(Convert.ToHexString(SHA256.HashData(entry)),
                Text(Field(package, "files"), entrypoint), StringComparison.OrdinalIgnoreCase))
                throw new IntakeReadException("install_invalid");
            return (python, launcher);
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException or JsonException
            or InvalidOperationException or FormatException or ArgumentException)
        { throw new IntakeReadException("install_invalid"); }
    }

    private static JsonDocument ReadMetadata(string path)
    {
        using var stream = File.OpenRead(path);
        if (stream.Length > 262_144) throw new IntakeReadException("install_invalid");
        return JsonDocument.Parse(stream);
    }
}
