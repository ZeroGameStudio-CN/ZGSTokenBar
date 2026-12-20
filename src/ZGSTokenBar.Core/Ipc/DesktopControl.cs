using System.Text.Json;
using System.Text.Json.Serialization.Metadata;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Core;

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

    public static HostCommandException Conflict(string target, long expectedRevision) => new(
        "state_conflict",
        $"The {target} revision changed before the update was applied.",
        retryable: true,
        details: new Dictionary<string, string>(StringComparer.Ordinal)
        {
            ["target"] = target,
            ["currentRevision"] = expectedRevision.ToString(System.Globalization.CultureInfo.InvariantCulture),
        });
}

public static class ModuleCatalog
{
    public const string SystemMetricsId = "zgstokenbar.metrics.system";
    public const string RouterId = "zgstokenbar.monitor.router";
    public const string ClaudeId = "zgstokenbar.provider.claude";
    public const string CodexId = "zgstokenbar.provider.codex";
    public const string CodexLocalUsageId = "zgstokenbar.usage.codex-local";
    public const string DeepSeekHarnessId = "zgstokenbar.provider.ai-gateway";

    public static readonly (string Id, string DisplayName, bool DefaultEnabled, bool Required)[] All =
    [
        (SystemMetricsId, "System Metrics", true, false),
        (ClaudeId, "Claude", true, false),
        (CodexId, "Codex", true, false),
        (CodexLocalUsageId, "Codex Local Usage", true, false),
        (RouterId, "Router", false, false),
        (DeepSeekHarnessId, "DeepSeek Harness", false, false),
    ];

    public static bool TryFind(string id, out (string Id, string DisplayName, bool DefaultEnabled, bool Required) entry)
    {
        foreach (var item in All)
        {
            if (string.Equals(item.Id, id, StringComparison.Ordinal))
            {
                entry = item;
                return true;
            }
        }
        entry = default;
        return false;
    }

    public static ModuleStatus[] ListFor(AppSettings settings) => All
        .Select(item => new ModuleStatus(
            item.Id,
            item.DisplayName,
            IsEnabled(settings, item.Id, item.DefaultEnabled),
            item.DefaultEnabled,
            item.Required))
        .ToArray();

    public static bool IsEnabled(AppSettings settings, string id, bool defaultEnabled) => id switch
    {
        ClaudeId => settings.IsEnabled(ProviderKind.Claude),
        CodexId => settings.IsEnabled(ProviderKind.Codex),
        CodexLocalUsageId => settings.IsEnabled(ProviderKind.Codex) && settings.IsPluginEnabled(id, true),
        _ => settings.IsPluginEnabled(id, defaultEnabled),
    };
}

public interface IDesktopControl
{
    ValueTask<IReadOnlyList<ModuleStatus>> ListModulesAsync(CancellationToken cancellationToken);
    ValueTask<ModuleStatus> SetModuleEnabledAsync(string moduleId, bool enabled, CancellationToken cancellationToken);
    ValueTask<MiniState> GetMiniStateAsync(CancellationToken cancellationToken);
    ValueTask<MiniMutationResult> SetMiniCollapsedAsync(bool collapsed, long expectedUiRevision, CancellationToken cancellationToken);
    ValueTask<MiniMutationResult> SetMiniAreaAsync(string areaId, bool? collapsed, int? width, long expectedUiRevision, CancellationToken cancellationToken);
    ValueTask<MiniMutationResult> MoveMiniAreaAsync(string areaId, string? beforeAreaId, long expectedUiRevision, CancellationToken cancellationToken);
    ValueTask<WindowInspection> InspectWindowAsync(CancellationToken cancellationToken);
    ValueTask<CodexHistoryExportChunk> ReadCodexHistoryAsync(CodexHistoryExportRequest request, CancellationToken cancellationToken) =>
        ValueTask.FromException<CodexHistoryExportChunk>(new HostCommandException("command_requires_desktop", "History export requires the native desktop."));
    ValueTask RequestRefreshAsync(bool reloadSettings, CancellationToken cancellationToken);
    ValueTask OpenSettingsAsync(CancellationToken cancellationToken);
    ValueTask OpenCodexImportsAsync(CancellationToken cancellationToken) =>
        ValueTask.FromException(new HostCommandException("command_requires_desktop", "Import picker requires the native desktop."));
    ValueTask<DockAccountDisplay> ConfigureAccountDisplayAsync(DockAccountDisplayRequest request, CancellationToken cancellationToken) =>
        ValueTask.FromException<DockAccountDisplay>(new HostCommandException("command_requires_desktop", "Account display requires the native desktop."));
    ValueTask<CodexAccountsResult> ManageCodexAccountsAsync(CodexAccountsRequest request, CancellationToken cancellationToken) =>
        ValueTask.FromException<CodexAccountsResult>(new HostCommandException("command_requires_desktop", "Account control requires the native desktop."));
    ValueTask<CockpitAccountsResult> ManageCockpitAccountsAsync(CockpitAccountsRequest request, CancellationToken cancellationToken) =>
        ValueTask.FromException<CockpitAccountsResult>(new HostCommandException("command_requires_desktop", "Cockpit sync requires the native desktop."));
    ValueTask SetRouterVisibleAsync(bool visible, CancellationToken cancellationToken, bool history = false, string? projectKey = null, bool details = false) =>
        ValueTask.FromException(new HostCommandException("command_requires_desktop", "Router view requires the native desktop."));
    ValueTask RequestExitAsync(CancellationToken cancellationToken);
}

public sealed class DesktopRpcDispatcher(IDesktopControl desktop, string productVersion)
{
    private long _revision;
    private long _configRevision;
    private long _uiRevision;

    public HostDescription Describe() => new(
        ZgsHostApi.MajorVersion,
        ZgsHostApi.MinorVersion,
        productVersion,
        Environment.ProcessId,
        "desktop",
        ["named-pipe", "modules", "mini", "window-inspect", "router"],
        new HostRevisions(Interlocked.Read(ref _revision), Interlocked.Read(ref _configRevision), Interlocked.Read(ref _uiRevision)));

    public static bool IsValidRequestId(string? value) =>
        !string.IsNullOrWhiteSpace(value)
        && value.Length <= 64
        && value.All(ch => char.IsAsciiLetterOrDigit(ch) || ch is '-' or '_' or '.');

    public async ValueTask<ApiResponseEnvelope> DispatchAsync(
        ApiRequestEnvelope request,
        CancellationToken cancellationToken)
    {
        if (request.SchemaVersion != ZgsHostApi.SchemaVersion)
        {
            return Failure(IsValidRequestId(request.RequestId) ? request.RequestId : "invalid",
                "api_version_unsupported", "Unsupported API schema version.");
        }
        if (!IsValidRequestId(request.RequestId) || string.IsNullOrWhiteSpace(request.Method))
        {
            return Failure(IsValidRequestId(request.RequestId) ? request.RequestId : "invalid",
                "invalid_request", "Request envelope is invalid.");
        }

        try
        {
            var result = request.Method switch
            {
                "host.describe" => ToElement(Describe(), ApiJsonContext.Default.HostDescription),
                "plugin.list" => ToElement((await desktop.ListModulesAsync(cancellationToken)).ToArray(), ApiJsonContext.Default.ModuleStatusArray),
                "plugin.setEnabled" => await SetModuleEnabledAsync(request.Params, cancellationToken),
                "ui.mini.get" => ToElement(await desktop.GetMiniStateAsync(cancellationToken), ApiJsonContext.Default.MiniState),
                "ui.mini.setCollapsed" => await MiniSetCollapsedAsync(request.Params, cancellationToken),
                "ui.mini.setArea" => await MiniSetAreaAsync(request.Params, cancellationToken),
                "ui.mini.moveArea" => await MiniMoveAreaAsync(request.Params, cancellationToken),
                "window.inspect" => ToElement(await desktop.InspectWindowAsync(cancellationToken), ApiJsonContext.Default.WindowInspection),
                "ui.codex.history.export" => ToElement(
                    await desktop.ReadCodexHistoryAsync(Deserialize<CodexHistoryExportRequest>(request.Params, ApiJsonContext.Default.CodexHistoryExportRequest), cancellationToken),
                    ApiJsonContext.Default.CodexHistoryExportChunk),
                "codex.accounts.manage" => ToElement(
                    await desktop.ManageCodexAccountsAsync(Deserialize<CodexAccountsRequest>(request.Params, ApiJsonContext.Default.CodexAccountsRequest), cancellationToken),
                    ApiJsonContext.Default.CodexAccountsResult),
                "cockpit.accounts.manage" => ToElement(
                    await desktop.ManageCockpitAccountsAsync(Deserialize<CockpitAccountsRequest>(request.Params, ApiJsonContext.Default.CockpitAccountsRequest), cancellationToken),
                    ApiJsonContext.Default.CockpitAccountsResult),
                "ui.codex.import.open" => await ActionAsync(() => desktop.OpenCodexImportsAsync(cancellationToken)),
                "ui.dock.accountDisplay" => ToElement(
                    await desktop.ConfigureAccountDisplayAsync(Deserialize<DockAccountDisplayRequest>(request.Params, ApiJsonContext.Default.DockAccountDisplayRequest), cancellationToken),
                    ApiJsonContext.Default.DockAccountDisplay),
                "app.requestRefresh" => await RefreshAsync(request.Params, cancellationToken),
                "app.openSettings" => await ActionAsync(() => desktop.OpenSettingsAsync(cancellationToken)),
                "ui.router.setVisible" => await RouterSetVisibleAsync(request.Params, cancellationToken),
                "app.requestExit" => await ActionAsync(() => desktop.RequestExitAsync(cancellationToken)),
                _ => throw new HostCommandException("unknown_method", "API method is not supported."),
            };
            return new(ZgsHostApi.SchemaVersion, request.RequestId, true, result, null);
        }
        catch (HostCommandException error)
        {
            return Failure(request.RequestId, error.Code, error.SafeMessage, error.Retryable, error.Details);
        }
        catch (OperationCanceledException)
        {
            return Failure(request.RequestId, "timeout", "Request was canceled or timed out.", retryable: true);
        }
        catch (Exception)
        {
            return Failure(request.RequestId, "internal", "Request could not be completed.");
        }
    }

    private async ValueTask<JsonElement> SetModuleEnabledAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["pluginId", "enabled", "expectedConfigRevision"]);
        var id = RequiredString(parameters, "pluginId");
        var enabled = RequiredBool(parameters, "enabled");
        var updated = await desktop.SetModuleEnabledAsync(id, enabled, cancellationToken);
        Interlocked.Increment(ref _configRevision);
        Interlocked.Increment(ref _revision);
        return ToElement(updated, ApiJsonContext.Default.ModuleStatus);
    }

    private async ValueTask<JsonElement> MiniSetCollapsedAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["collapsed", "expectedUiRevision"]);
        var result = await desktop.SetMiniCollapsedAsync(
            RequiredBool(parameters, "collapsed"),
            RequiredInt64(parameters, "expectedUiRevision"),
            cancellationToken);
        SyncUiRevision(result.UiRevision);
        return ToElement(result, ApiJsonContext.Default.MiniMutationResult);
    }

    private async ValueTask<JsonElement> MiniSetAreaAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["areaId", "collapsed", "width", "expectedUiRevision"]);
        var result = await desktop.SetMiniAreaAsync(
            RequiredString(parameters, "areaId"),
            OptionalBool(parameters, "collapsed"),
            OptionalInt32(parameters, "width"),
            RequiredInt64(parameters, "expectedUiRevision"),
            cancellationToken);
        SyncUiRevision(result.UiRevision);
        return ToElement(result, ApiJsonContext.Default.MiniMutationResult);
    }

    private async ValueTask<JsonElement> MiniMoveAreaAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["areaId", "beforeAreaId", "expectedUiRevision"]);
        var result = await desktop.MoveMiniAreaAsync(
            RequiredString(parameters, "areaId"),
            OptionalString(parameters, "beforeAreaId"),
            RequiredInt64(parameters, "expectedUiRevision"),
            cancellationToken);
        SyncUiRevision(result.UiRevision);
        return ToElement(result, ApiJsonContext.Default.MiniMutationResult);
    }

    private async ValueTask<JsonElement> RefreshAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["reloadSettings"]);
        await desktop.RequestRefreshAsync(OptionalBool(parameters, "reloadSettings") == true, cancellationToken);
        return EmptyObject();
    }

    private async ValueTask<JsonElement> RouterSetVisibleAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["visible", "history", "projectKey", "details"]);
        await desktop.SetRouterVisibleAsync(
            RequiredBool(parameters, "visible"),
            cancellationToken,
            OptionalBool(parameters, "history") == true,
            OptionalString(parameters, "projectKey"),
            OptionalBool(parameters, "details") == true);
        return EmptyObject();
    }

    private static async ValueTask<JsonElement> ActionAsync(Func<ValueTask> action)
    {
        await action();
        return EmptyObject();
    }

    private void SyncUiRevision(long uiRevision)
    {
        Interlocked.Exchange(ref _uiRevision, uiRevision);
        Interlocked.Increment(ref _revision);
    }

    private static T Deserialize<T>(JsonElement? parameters, JsonTypeInfo<T> typeInfo)
    {
        if (parameters is not { ValueKind: JsonValueKind.Object } obj)
            throw new HostCommandException("invalid_request", "Request params must be a JSON object.");
        try
        {
            return obj.Deserialize(typeInfo) ?? throw new HostCommandException("invalid_request", "Request params are invalid.");
        }
        catch (JsonException)
        {
            throw new HostCommandException("invalid_request", "Request params are invalid.");
        }
    }

    private static void EnsureFields(JsonElement? parameters, string[] allowed)
    {
        if (parameters is null || parameters.Value.ValueKind == JsonValueKind.Null) return;
        if (parameters.Value.ValueKind != JsonValueKind.Object)
            throw new HostCommandException("invalid_request", "Request params must be a JSON object.");
        foreach (var property in parameters.Value.EnumerateObject())
        {
            if (!allowed.Contains(property.Name, StringComparer.Ordinal))
                throw new HostCommandException("invalid_request", $"Unknown parameter: {property.Name}");
        }
    }

    private static string RequiredString(JsonElement? parameters, string name) =>
        OptionalString(parameters, name) is { Length: > 0 } value
            ? value
            : throw new HostCommandException("invalid_request", $"Parameter '{name}' is required.");

    private static string? OptionalString(JsonElement? parameters, string name)
    {
        if (parameters is not { ValueKind: JsonValueKind.Object } obj || !obj.TryGetProperty(name, out var prop)) return null;
        if (prop.ValueKind == JsonValueKind.Null) return null;
        if (prop.ValueKind != JsonValueKind.String) throw new HostCommandException("invalid_request", $"Parameter '{name}' must be a string.");
        return prop.GetString();
    }

    private static bool RequiredBool(JsonElement? parameters, string name) =>
        OptionalBool(parameters, name) ?? throw new HostCommandException("invalid_request", $"Parameter '{name}' is required.");

    private static bool? OptionalBool(JsonElement? parameters, string name)
    {
        if (parameters is not { ValueKind: JsonValueKind.Object } obj || !obj.TryGetProperty(name, out var prop)) return null;
        if (prop.ValueKind == JsonValueKind.Null) return null;
        if (prop.ValueKind is not (JsonValueKind.True or JsonValueKind.False))
            throw new HostCommandException("invalid_request", $"Parameter '{name}' must be a boolean.");
        return prop.GetBoolean();
    }

    private static long RequiredInt64(JsonElement? parameters, string name)
    {
        if (parameters is not { ValueKind: JsonValueKind.Object } obj
            || !obj.TryGetProperty(name, out var prop)
            || prop.ValueKind != JsonValueKind.Number
            || !prop.TryGetInt64(out var value))
            throw new HostCommandException("invalid_request", $"Parameter '{name}' must be an integer.");
        return value;
    }

    private static int? OptionalInt32(JsonElement? parameters, string name)
    {
        if (parameters is not { ValueKind: JsonValueKind.Object } obj || !obj.TryGetProperty(name, out var prop)) return null;
        if (prop.ValueKind == JsonValueKind.Null) return null;
        if (prop.ValueKind != JsonValueKind.Number || !prop.TryGetInt32(out var value))
            throw new HostCommandException("invalid_request", $"Parameter '{name}' must be an integer.");
        return value;
    }

    private static JsonElement ToElement<T>(T value, JsonTypeInfo<T> typeInfo) =>
        JsonSerializer.SerializeToElement(value, typeInfo);

    private static JsonElement EmptyObject()
    {
        using var doc = JsonDocument.Parse("{}");
        return doc.RootElement.Clone();
    }

    private static ApiResponseEnvelope Failure(string requestId, string code, string message, bool retryable = false, IReadOnlyDictionary<string, string>? details = null) =>
        new(ZgsHostApi.SchemaVersion, requestId, false, null, new(code, message, retryable, details));
}
