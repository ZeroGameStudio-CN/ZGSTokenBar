using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading.Channels;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Host;

public sealed partial class ZgsTokenBarHost
{
    private IReadOnlyList<IZgsPlugin> DependencyOrder()
    {
        var result = new List<IZgsPlugin>(_plugins.Count);
        var remaining = _plugins.ToDictionary(plugin => plugin.Manifest.Id, StringComparer.Ordinal);
        while (remaining.Count > 0)
        {
            var ready = remaining.Values
                .Where(plugin => plugin.Manifest.Requires.All(id => result.Any(item => item.Manifest.Id == id)))
                .OrderBy(plugin => plugin.Manifest.Order)
                .ThenBy(plugin => plugin.Manifest.Id, StringComparer.Ordinal)
                .ToArray();
            if (ready.Length == 0) throw new InvalidOperationException("Plugin dependency cycle.");
            foreach (var plugin in ready)
            {
                result.Add(plugin);
                remaining.Remove(plugin.Manifest.Id);
            }
        }
        return result;
    }

    private async ValueTask StartPluginAsync(
        IZgsPlugin plugin,
        CancellationToken cancellationToken)
    {
        var pluginRoot = Path.Combine(_dataRoot, "plugin-data", plugin.Manifest.Id);
        Directory.CreateDirectory(pluginRoot);
        await plugin.StartAsync(
            new PluginStartContext(_profile.Name, pluginRoot, DateTimeOffset.UtcNow)
            {
                HostDataRoot = _dataRoot,
            },
            cancellationToken);
        if (plugin.Manifest.Runtime != PluginRuntime.Process) return;
        try
        {
            ValidateRuntimeCatalog();
        }
        catch (InvalidOperationException)
        {
            try { await plugin.StopAsync(CancellationToken.None); }
            catch { }
            throw new HostCommandException(
                "trust_failed",
                "Plugin runtime catalog conflicts with the active host.");
        }
    }

    private void ValidateRuntimeCatalog()
    {
        var commandIds = new HashSet<string>(StringComparer.Ordinal);
        var commandNames = new HashSet<string>(StringComparer.Ordinal);
        var settingsIds = new HashSet<string>(StringComparer.Ordinal);
        foreach (var plugin in _plugins)
        {
            if (PluginValidation.ValidateCommands(plugin.Manifest, plugin.Commands).Count > 0
                || PluginValidation.ValidateSettings(plugin.Manifest, plugin.Settings).Count > 0)
            {
                throw new InvalidOperationException("Plugin runtime catalog is invalid.");
            }
            foreach (var command in plugin.Commands)
            {
                var fullName = $"{command.Namespace}.{command.Name}";
                if (!string.Equals(command.PluginId, plugin.Manifest.Id, StringComparison.Ordinal)
                    || !string.Equals(
                        command.Namespace,
                        plugin.Manifest.CommandNamespace,
                        StringComparison.Ordinal)
                    || !PluginValidation.IsStableId(command.Id)
                    || !commandIds.Add(command.Id)
                    || !commandNames.Add(fullName))
                {
                    throw new InvalidOperationException("Plugin command catalog is invalid.");
                }
            }
            foreach (var settings in plugin.Settings)
            {
                if (!string.Equals(settings.PluginId, plugin.Manifest.Id, StringComparison.Ordinal)
                    || !PluginValidation.IsStableId(settings.Id)
                    || !settingsIds.Add(settings.Id))
                {
                    throw new InvalidOperationException("Plugin settings catalog is invalid.");
                }
            }
        }
    }

    private static IEnumerable<string> ContributionIds(PluginDataSnapshot snapshot) =>
        snapshot.MiniCards.Select(card => card.Id)
            .Concat(snapshot.Details.Select(detail => detail.Id));

    private List<Subscription>? EnqueueEventLocked(HostEvent hostEvent)
    {
        List<Subscription>? backpressured = null;
        foreach (var subscription in _subscriptions.ToArray())
        {
            if (subscription.TryWrite(hostEvent)) continue;
            _subscriptions.Remove(subscription);
            (backpressured ??= []).Add(subscription);
        }
        return backpressured;
    }

    private static void FailBackpressured(List<Subscription>? backpressured)
    {
        if (backpressured is null) return;
        foreach (var subscription in backpressured)
        {
            subscription.FailBackpressure();
        }
    }

    private void PublishEvent(HostEvent hostEvent)
    {
        List<Subscription>? backpressured;
        lock (_sync) backpressured = EnqueueEventLocked(hostEvent);
        FailBackpressured(backpressured);
    }

    private HostEvent EventLocked(string type, string value) =>
        new(
            Convert.ToHexString(RandomNumberGenerator.GetBytes(12)).ToLowerInvariant(),
            _revision,
            type,
            ObjectElement(("value", value)));

    private HostRevisions RevisionsLocked() =>
        new(
            _revision,
            _configRevision,
            _uiRevision,
            new Dictionary<string, long>(_dataRevisions, StringComparer.Ordinal));

    private void InvalidateCursorsLocked(string pluginId)
    {
        foreach (var key in _cursors
                     .Where(pair => pair.Value.PluginId == pluginId)
                     .Select(pair => pair.Key)
                     .ToArray())
        {
            _cursors.Remove(key);
        }
    }

    private void PruneCursorsLocked(DateTimeOffset now)
    {
        foreach (var key in _cursors
                     .Where(pair => now - pair.Value.CreatedAt > CursorLifetime)
                     .Select(pair => pair.Key)
                     .ToArray())
        {
            _cursors.Remove(key);
        }
    }

    private void TrimCursorsLocked()
    {
        while (_cursors.Count >= MaximumCursors)
        {
            var oldest = _cursors.OrderBy(pair => pair.Value.CreatedAt).First();
            _cursors.Remove(oldest.Key);
        }
    }

    private static IReadOnlyList<JsonElement> FlattenData(PluginDataSnapshot snapshot)
    {
        var items = new List<JsonElement>();
        foreach (var card in snapshot.MiniCards)
        {
            items.Add(JsonSerializer.SerializeToElement(card, PluginSdkJsonContext.Default.MiniCardContribution));
        }
        foreach (var detail in snapshot.Details)
        {
            items.Add(JsonSerializer.SerializeToElement(detail, PluginSdkJsonContext.Default.DetailContribution));
        }
        return items;
    }

    private static PluginDataSnapshot EmptySnapshot(PluginManifest manifest, bool enabled)
    {
        var now = DateTimeOffset.UtcNow;
        return new(
            manifest.Id,
            now,
            new(
                enabled ? PluginHealthCode.Waiting : PluginHealthCode.Disabled,
                false,
                enabled,
                now,
                enabled ? "plugin.waiting" : "plugin.disabled"),
            [],
            []);
    }

    private static PluginDataSnapshot StartFailure(
        PluginManifest manifest,
        PluginHealthCode code)
    {
        var now = DateTimeOffset.UtcNow;
        return new(
            manifest.Id,
            now,
            new(code, false, false, now, "plugin.start_failed"),
            [],
            []);
    }

    public async ValueTask DisposeAsync()
    {
        Subscription[] subscriptions;
        lock (_sync)
        {
            if (_disposed) return;
            _disposed = true;
            _lifetimeCancellation.Cancel();
            subscriptions = _subscriptions.ToArray();
            _subscriptions.Clear();
        }
        foreach (var subscription in subscriptions) subscription.Complete();
        // Do not dispose refresh/config gates or plugin instances while a
        // caller is still inside a host operation. Named-pipe shutdown cancels
        // those callers; this drain keeps their finally blocks safe even when
        // a plugin takes a little longer to observe cancellation.
        await DrainOperationsAsync();
        if (_started)
        {
            foreach (var plugin in DependencyOrder().Reverse())
            {
                if (!_enabled[plugin.Manifest.Id]) continue;
                try { await plugin.StopAsync(CancellationToken.None); }
                catch { }
            }
        }
        foreach (var gate in _refreshGates.Values) gate.Dispose();
        _configGate.Dispose();
        _lifetimeCancellation.Dispose();
        foreach (var plugin in _plugins)
        {
            try { await plugin.DisposeAsync(); }
            catch { }
        }
    }

    private void ThrowIfDisposed()
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
    }

    private bool TryEnterOperation()
    {
        lock (_sync)
        {
            if (_disposed) return false;
            _activeOperations++;
            return true;
        }
    }

    private void ExitOperation()
    {
        TaskCompletionSource<bool>? completion = null;
        lock (_sync)
        {
            if (--_activeOperations == 0 && _disposed)
            {
                completion = _drainCompletion;
            }
        }
        completion?.TrySetResult(true);
    }

    private Task DrainOperationsAsync()
    {
        lock (_sync)
        {
            if (_activeOperations == 0) return Task.CompletedTask;
            return (_drainCompletion ??= new TaskCompletionSource<bool>(
                TaskCreationOptions.RunContinuationsAsynchronously)).Task;
        }
    }

    private static ApiResponseEnvelope Failure(
        string requestId,
        string code,
        string message,
        bool retryable = false,
        IReadOnlyDictionary<string, string>? details = null) =>
        new(1, ValidRequestId(requestId) ? requestId! : "invalid", false, null, new(code, message, retryable, details));

    private static bool ValidRequestId(string? value) =>
        value is { Length: >= 1 and <= 64 }
        && value.All(character => character is >= '!' and <= '~');

    private static JsonElement ToElement<T>(T value, System.Text.Json.Serialization.Metadata.JsonTypeInfo<T> typeInfo) =>
        JsonSerializer.SerializeToElement(value, typeInfo);

    private static JsonElement ObjectElement(params (string Key, object Value)[] values)
    {
        using var stream = new MemoryStream();
        using (var writer = new Utf8JsonWriter(stream))
        {
            writer.WriteStartObject();
            foreach (var (key, value) in values)
            {
                writer.WritePropertyName(key);
                switch (value)
                {
                    case string text: writer.WriteStringValue(text); break;
                    case bool boolean: writer.WriteBooleanValue(boolean); break;
                    case int number: writer.WriteNumberValue(number); break;
                    case long number: writer.WriteNumberValue(number); break;
                    default: writer.WriteStringValue(value.ToString()); break;
                }
            }
            writer.WriteEndObject();
        }
        return JsonDocument.Parse(stream.ToArray()).RootElement.Clone();
    }

    private static JsonElement Parameters(JsonElement? parameters)
    {
        if (parameters is not JsonElement value
            || value.ValueKind is not JsonValueKind.Object)
        {
            throw new HostCommandException("invalid_request", "params must be an object.");
        }
        return value;
    }

    private static void EnsureFields(JsonElement? parameters, IReadOnlyCollection<string> allowed)
    {
        if (parameters is null || parameters.Value.ValueKind is JsonValueKind.Null) return;
        var value = Parameters(parameters);
        foreach (var property in value.EnumerateObject())
        {
            if (!allowed.Contains(property.Name))
            {
                throw new HostCommandException("invalid_request", "params contains an unknown field.");
            }
        }
    }

    private static string RequiredString(
        JsonElement? parameters,
        string name,
        IReadOnlyCollection<string>? allowed = null)
    {
        if (allowed is not null) EnsureFields(parameters, allowed);
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property)
            || property.ValueKind is not JsonValueKind.String
            || string.IsNullOrWhiteSpace(property.GetString()))
        {
            throw new HostCommandException("invalid_request", $"{name} is required.");
        }
        return property.GetString()!;
    }

    private static string? OptionalString(JsonElement? parameters, string name)
    {
        if (parameters is null || parameters.Value.ValueKind is JsonValueKind.Null) return null;
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property)
            || property.ValueKind is JsonValueKind.Null) return null;
        if (property.ValueKind is not JsonValueKind.String)
        {
            throw new HostCommandException("invalid_request", $"{name} must be a string.");
        }
        return property.GetString();
    }

    private static bool RequiredBoolean(JsonElement? parameters, string name)
    {
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property)
            || property.ValueKind is not (JsonValueKind.True or JsonValueKind.False))
        {
            throw new HostCommandException("invalid_request", $"{name} is required.");
        }
        return property.GetBoolean();
    }

    private static bool? OptionalBoolean(JsonElement? parameters, string name)
    {
        if (parameters is null || parameters.Value.ValueKind is JsonValueKind.Null) return null;
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property)
            || property.ValueKind is JsonValueKind.Null) return null;
        if (property.ValueKind is not (JsonValueKind.True or JsonValueKind.False))
        {
            throw new HostCommandException("invalid_request", $"{name} must be a boolean.");
        }
        return property.GetBoolean();
    }

    private static long RequiredInt64(JsonElement? parameters, string name)
    {
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property) || !property.TryGetInt64(out var number))
        {
            throw new HostCommandException("invalid_request", $"{name} is required.");
        }
        return number;
    }

    private static long? OptionalInt64(JsonElement? parameters, string name)
    {
        if (parameters is null || parameters.Value.ValueKind is JsonValueKind.Null) return null;
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property)
            || property.ValueKind is JsonValueKind.Null) return null;
        if (!property.TryGetInt64(out var number))
        {
            throw new HostCommandException("invalid_request", $"{name} must be an integer.");
        }
        return number;
    }

    private static int? OptionalInt32(JsonElement? parameters, string name)
    {
        var value = parameters is null || parameters.Value.ValueKind is JsonValueKind.Null
            ? default
            : Parameters(parameters);
        if (value.ValueKind is not JsonValueKind.Object
            || !value.TryGetProperty(name, out var property)
            || property.ValueKind is JsonValueKind.Null) return null;
        if (!property.TryGetInt32(out var number))
        {
            throw new HostCommandException("invalid_request", $"{name} must be an integer.");
        }
        return number;
    }

    private static IReadOnlyList<string> StringArray(JsonElement? parameters, string name)
    {
        if (parameters is null || parameters.Value.ValueKind is JsonValueKind.Null) return [];
        var value = Parameters(parameters);
        if (!value.TryGetProperty(name, out var property)) return [];
        if (property.ValueKind is not JsonValueKind.Array)
        {
            throw new HostCommandException("invalid_request", $"{name} must be an array.");
        }
        var result = new List<string>();
        foreach (var item in property.EnumerateArray())
        {
            if (item.ValueKind is not JsonValueKind.String)
            {
                throw new HostCommandException("invalid_request", $"{name} must contain strings.");
            }
            result.Add(item.GetString() ?? string.Empty);
        }
        return result;
    }

    private static JsonElement? Child(JsonElement? parameters, string name)
    {
        if (parameters is null || parameters.Value.ValueKind is JsonValueKind.Null) return null;
        var value = Parameters(parameters);
        return value.TryGetProperty(name, out var child) ? child.Clone() : null;
    }

    private sealed record CursorState(
        string PluginId,
        long DataRevision,
        int NextIndex,
        DateTimeOffset CreatedAt);

    public sealed class Subscription
    {
        private readonly Channel<HostEvent> _channel = Channel.CreateBounded<HostEvent>(
            new BoundedChannelOptions(32)
            {
                SingleReader = true,
                SingleWriter = false,
                FullMode = BoundedChannelFullMode.Wait,
            });

        internal Subscription(bool includeValues, SnapshotSummary initial)
        {
            IncludeValues = includeValues;
            Initial = initial;
        }

        public bool IncludeValues { get; }
        public SnapshotSummary Initial { get; }
        public ChannelReader<HostEvent> Events => _channel.Reader;
        internal bool TryWrite(HostEvent value) => _channel.Writer.TryWrite(value);
        internal void Complete() => _channel.Writer.TryComplete();
        internal void FailBackpressure() => _channel.Writer.TryComplete(
            new HostCommandException("event_backpressure", "Event subscriber fell behind.", true));
    }
}

public sealed class HostCommandException : Exception
{
    public HostCommandException(
        string code,
        string safeMessage,
        bool retryable = false,
        IReadOnlyDictionary<string, string>? details = null)
        : base(safeMessage)
    {
        Code = code;
        SafeMessage = safeMessage;
        Retryable = retryable;
        Details = details;
    }

    public string Code { get; }
    public string SafeMessage { get; }
    public bool Retryable { get; }
    public IReadOnlyDictionary<string, string>? Details { get; }

    public static HostCommandException Conflict(string domain, long currentRevision) =>
        new(
            "state_conflict",
            "State revision changed.",
            false,
            new Dictionary<string, string>(StringComparer.Ordinal)
            {
                ["domain"] = domain,
                ["currentRevision"] = currentRevision.ToString(System.Globalization.CultureInfo.InvariantCulture),
            });
}
