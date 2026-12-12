using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading.Channels;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Host;

public sealed partial class ZgsTokenBarHost
{
    public async ValueTask<ApiResponseEnvelope> DispatchAsync(
        ApiRequestEnvelope request,
        CancellationToken cancellationToken = default)
    {
        if (request.SchemaVersion != 1)
        {
            return Failure(request.RequestId, "api_version_unsupported", "API schema is unsupported.");
        }
        if (!ValidRequestId(request.RequestId))
        {
            return Failure(request.RequestId, "invalid_request", "requestId is invalid.");
        }
        if (string.IsNullOrWhiteSpace(request.Method))
        {
            return Failure(request.RequestId, "invalid_request", "method is required.");
        }
        if (!TryEnterOperation())
        {
            return Failure(request.RequestId, "app_disposed", "The host is shutting down.", true);
        }

        try
        {
            var result = request.Method switch
            {
                "host.describe" => ToElement(Describe(), ApiJsonContext.Default.HostDescription),
                "profile.get" => ToElement(GetProfile(), ApiJsonContext.Default.EffectiveProfile),
                "plugin.list" => ToElement(ListPlugins().ToArray(), ApiJsonContext.Default.PluginStatusArray),
                "plugin.describe" => DescribePluginRequest(request.Params),
                "plugin.data.get" => ReadPluginDataRequest(request.Params),
                "plugin.setEnabled" => await SetEnabledRequestAsync(request.Params, cancellationToken),
                "plugin.refresh" => await RefreshRequestAsync(request.Params, cancellationToken),
                "plugin.reconcileCredentials" => await ReconcileCredentialsRequestAsync(
                    request.Params,
                    cancellationToken),
                "snapshot.get" => SnapshotRequest(request.Params),
                "commands.list" => CommandsListRequest(),
                "commands.invoke" => await InvokeCommandRequestAsync(request.Params, cancellationToken),
                "ui.mini.get" => await MiniGetAsync(cancellationToken),
                "ui.mini.setCollapsed" => await MiniSetAsync(request.Params, cancellationToken),
                "ui.mini.setArea" => await MiniAreaSetAsync(request.Params, cancellationToken),
                "ui.mini.moveArea" => await MiniAreaMoveAsync(request.Params, cancellationToken),
                "window.inspect" => await WindowInspectAsync(cancellationToken),
                "ui.codex.history.export" => await CodexHistoryExportAsync(request.Params, cancellationToken),
                "codex.accounts.manage" => await CodexAccountsAsync(request.Params, cancellationToken),
                "cockpit.accounts.manage" => await CockpitAccountsAsync(request.Params, cancellationToken),
                "ui.codex.import.open" => await OpenCodexImportsAsync(request.Params, cancellationToken),
                "ui.dock.accountDisplay" => await DockAccountDisplayAsync(request.Params, cancellationToken),
                "app.requestRefresh" => await RequestRefreshAsync(request.Params, cancellationToken),
                "app.openSettings" => await OpenSettingsAsync(cancellationToken),
                "ui.router.setVisible" => await RouterVisibleAsync(request.Params, cancellationToken),
                "app.requestExit" => await RequestExitAsync(cancellationToken),
                "events.watch" => throw new HostCommandException("invalid_request", "events.watch requires a streaming transport."),
                _ => throw new HostCommandException("unknown_method", "API method is unknown."),
            };
            return new(1, request.RequestId, true, result, null);
        }
        catch (HostCommandException exception)
        {
            return Failure(request.RequestId, exception.Code, exception.SafeMessage, exception.Retryable, exception.Details);
        }
        catch (OperationCanceledException)
        {
            return Failure(request.RequestId, "timeout", "Operation timed out.", true);
        }
        catch
        {
            return Failure(request.RequestId, "internal", "Operation failed.");
        }
        finally
        {
            ExitOperation();
        }
    }

    private JsonElement DescribePluginRequest(JsonElement? parameters)
    {
        var pluginId = RequiredString(parameters, "pluginId", ["pluginId"]);
        var status = DescribePlugin(pluginId)
            ?? throw new HostCommandException("plugin_not_found", "Plugin was not found.");
        return ToElement(status, ApiJsonContext.Default.PluginStatus);
    }

    private JsonElement ReadPluginDataRequest(JsonElement? parameters)
    {
        EnsureFields(parameters, ["pluginId", "cursor", "pageSize"]);
        var pluginId = RequiredString(parameters, "pluginId");
        var cursor = OptionalString(parameters, "cursor");
        var pageSize = OptionalInt32(parameters, "pageSize") ?? 20;
        return ToElement(ReadPluginData(pluginId, cursor, pageSize), ApiJsonContext.Default.PagedPluginData);
    }

    private async ValueTask<JsonElement> SetEnabledRequestAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["pluginId", "enabled", "expectedConfigRevision"]);
        var pluginId = RequiredString(parameters, "pluginId");
        var enabled = RequiredBoolean(parameters, "enabled");
        var expected = RequiredInt64(parameters, "expectedConfigRevision");
        await SetEnabledAsync(pluginId, enabled, expected, cancellationToken);
        return ToElement(Describe(), ApiJsonContext.Default.HostDescription);
    }

    private async ValueTask<JsonElement> RefreshRequestAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["pluginId"]);
        var pluginId = OptionalString(parameters, "pluginId");
        if (pluginId is not null)
        {
            await RefreshPluginAsync(pluginId, "api", cancellationToken);
        }
        else
        {
            foreach (var plugin in _plugins.Where(plugin => _enabled[plugin.Manifest.Id]))
            {
                try
                {
                    await RefreshPluginAsync(plugin.Manifest.Id, "api", cancellationToken);
                }
                catch (HostCommandException)
                {
                    // A full refresh preserves per-plugin failure isolation.
                }
            }
        }
        return ToElement(Snapshot(false, pluginId), ApiJsonContext.Default.SnapshotSummary);
    }

    private async ValueTask<JsonElement> ReconcileCredentialsRequestAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        var pluginId = RequiredString(parameters, "pluginId", ["pluginId"]);
        if (!_pluginsById.ContainsKey(pluginId))
        {
            throw new HostCommandException("plugin_not_found", "Plugin was not found.");
        }
        if (_enabled[pluginId])
        {
            await RefreshPluginAsync(pluginId, "credential_reconcile", cancellationToken);
        }
        return ObjectElement(("pluginId", pluginId), ("reconciled", true));
    }

    private JsonElement SnapshotRequest(JsonElement? parameters)
    {
        EnsureFields(parameters, ["pluginId", "includeValues"]);
        var pluginId = OptionalString(parameters, "pluginId");
        var includeValues = OptionalBoolean(parameters, "includeValues") ?? false;
        return ToElement(Snapshot(includeValues, pluginId), ApiJsonContext.Default.SnapshotSummary);
    }

    private JsonElement CommandsListRequest()
    {
        var commands = _plugins
            .Where(plugin => _enabled[plugin.Manifest.Id])
            .SelectMany(plugin => plugin.Commands)
            .OrderBy(command => command.Namespace, StringComparer.Ordinal)
            .ThenBy(command => command.Name, StringComparer.Ordinal)
            .ToArray();
        return ToElement(commands, PluginSdkJsonContext.Default.CommandDescriptorArray);
    }

    private async ValueTask<JsonElement> RouterVisibleAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["visible", "history", "projectKey", "details"]);
        var visible = RequiredBoolean(parameters, "visible");
        var history = OptionalBoolean(parameters, "history") ?? false;
        var details = OptionalBoolean(parameters, "details") ?? false;
        var project = OptionalString(parameters, "projectKey");
        var selections = (history ? 1 : 0) + (details ? 1 : 0) + (project is null ? 0 : 1);
        if (selections > (visible ? 1 : 0) || project is not null and not "all"
            && (project.Length != 64 || !project.All(c => c is >= '0' and <= '9' or >= 'a' and <= 'f')))
            throw new HostCommandException("invalid_request", "Invalid Router presentation selection.");
        var desktop = RequireDesktop();
        await desktop.SetRouterVisibleAsync(visible, cancellationToken, history, project, details);
        using var result = JsonDocument.Parse(visible ? "{\"visible\":true}" : "{\"visible\":false}");
        return result.RootElement.Clone();
    }

    private async ValueTask<JsonElement> InvokeCommandRequestAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["commandId", "arguments", "params", "expectedRevision"]);
        var commandId = RequiredString(parameters, "commandId");
        var command = _plugins
            .SelectMany(plugin => plugin.Commands)
            .FirstOrDefault(candidate => string.Equals(candidate.Id, commandId, StringComparison.Ordinal))
            ?? throw new HostCommandException("unknown_method", "Command was not found.");
        if (command.SecretSlots.Count > 0)
        {
            throw new HostCommandException("credential_forbidden", "Secret commands cannot cross the local API.");
        }
        var plugin = _pluginsById[command.PluginId];
        if (plugin is not ICommandContributor contributor)
        {
            throw new HostCommandException("unknown_method", "Command has no handler.");
        }
        var arguments = StringArray(parameters, "arguments");
        var commandParams = Child(parameters, "params");
        var expected = OptionalInt64(parameters, "expectedRevision");

        var gate = _refreshGates[command.PluginId];
        using var operationCancellation = CancellationTokenSource.CreateLinkedTokenSource(
            cancellationToken,
            _lifetimeCancellation.Token);
        await gate.WaitAsync(operationCancellation.Token);
        try
        {
            bool startupTrustFailed;
            lock (_sync)
            {
                ThrowIfDisposed();
                if (!_enabled[command.PluginId])
                {
                    throw new HostCommandException("plugin_disabled", "Plugin is disabled.");
                }
                startupTrustFailed = _startupTrustFailed.Contains(command.PluginId);
            }
            if (startupTrustFailed)
            {
                throw new HostCommandException("trust_failed", "Plugin failed startup trust validation.");
            }
            if (plugin is ProcessPluginProxy proxy && !proxy.IsRunning)
            {
                await StartPluginAsync(proxy, operationCancellation.Token);
            }
            var result = await contributor.InvokeAsync(
                new CommandInvocation(commandId, arguments, commandParams, expected),
                operationCancellation.Token);
            if (!result.Ok)
            {
                throw new HostCommandException(
                    result.Error?.Code ?? "internal",
                    result.Error?.Message ?? "Command failed.",
                    result.Error?.Retryable ?? false,
                    result.Error?.Details);
            }
            return result.Value ?? ObjectElement(("ok", true));
        }
        finally
        {
            gate.Release();
        }
    }

    private async ValueTask<JsonElement> MiniGetAsync(CancellationToken cancellationToken)
    {
        var desktop = RequireDesktop();
        var state = await desktop.GetMiniStateAsync(cancellationToken);
        lock (_sync) _uiRevision = Math.Max(_uiRevision, state.UiRevision);
        return ToElement(state, ApiJsonContext.Default.MiniState);
    }

    private async ValueTask<JsonElement> MiniSetAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["collapsed", "expectedUiRevision"]);
        var collapsed = RequiredBoolean(parameters, "collapsed");
        var expected = RequiredInt64(parameters, "expectedUiRevision");
        var result = await RequireDesktop().SetMiniCollapsedAsync(collapsed, expected, cancellationToken);
        return RecordMiniMutation(result, collapsed ? "collapsed" : "expanded");
    }

    private async ValueTask<JsonElement> MiniAreaSetAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["areaId", "collapsed", "width", "expectedUiRevision"]);
        var areaId = RequiredString(parameters, "areaId");
        if (!PluginValidation.IsStableId(areaId))
        {
            throw new HostCommandException("invalid_request", "areaId is invalid.");
        }
        var collapsed = OptionalBoolean(parameters, "collapsed");
        var width = OptionalInt32(parameters, "width");
        if (collapsed is null && width is null)
        {
            throw new HostCommandException("invalid_request", "collapsed or width is required.");
        }
        var expected = RequiredInt64(parameters, "expectedUiRevision");
        var result = await RequireDesktop().SetMiniAreaAsync(
            areaId,
            collapsed,
            width,
            expected,
            cancellationToken);
        return RecordMiniMutation(result, areaId);
    }

    private async ValueTask<JsonElement> MiniAreaMoveAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["areaId", "beforeAreaId", "expectedUiRevision"]);
        var areaId = RequiredString(parameters, "areaId");
        var beforeAreaId = OptionalString(parameters, "beforeAreaId");
        if (!PluginValidation.IsStableId(areaId)
            || (beforeAreaId is not null && !PluginValidation.IsStableId(beforeAreaId)))
        {
            throw new HostCommandException("invalid_request", "areaId is invalid.");
        }
        var expected = RequiredInt64(parameters, "expectedUiRevision");
        var result = await RequireDesktop().MoveMiniAreaAsync(
            areaId,
            beforeAreaId,
            expected,
            cancellationToken);
        return RecordMiniMutation(result, areaId);
    }

    private JsonElement RecordMiniMutation(MiniMutationResult result, string eventValue)
    {
        List<Subscription>? backpressured = null;
        lock (_sync)
        {
            var changed = result.UiRevision > _uiRevision;
            _uiRevision = Math.Max(_uiRevision, result.UiRevision);
            if (changed)
            {
                _revision = Math.Max(_revision + 1, result.Revision);
                backpressured = EnqueueEventLocked(EventLocked("ui.mini.changed", eventValue));
            }
        }
        FailBackpressured(backpressured);
        return ToElement(result, ApiJsonContext.Default.MiniMutationResult);
    }

    private async ValueTask<JsonElement> WindowInspectAsync(CancellationToken cancellationToken) =>
        ToElement(await RequireDesktop().InspectWindowAsync(cancellationToken), ApiJsonContext.Default.WindowInspection);

    private async ValueTask<JsonElement> CodexHistoryExportAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        var desktop = RequireDesktop();
        EnsureFields(parameters, ["period", "model", "project", "search", "sortColumn", "descending", "offset", "snapshot"]);
        CodexHistoryExportRequest? request;
        try { request = parameters is { } value ? JsonSerializer.Deserialize(value, ApiJsonContext.Default.CodexHistoryExportRequest) : new(); }
        catch (JsonException) { throw new HostCommandException("invalid_request", "History export parameters are invalid."); }
        if (request is null || request.Period is not ("retained" or "today" or "7d" or "30d")
            || request.Offset is < 0 or > 16 * 1024 * 1024 || request.SortColumn is < -1 or > 9
            || request.Search is null || request.Search.Length > 160 || request.Model?.Length > 512
            || request.Project?.Length > 512 || request.Snapshot is { Length: not 64 })
            throw new HostCommandException("invalid_request", "History export parameters are invalid.");
        return ToElement(await desktop.ReadCodexHistoryAsync(request, cancellationToken), ApiJsonContext.Default.CodexHistoryExportChunk);
    }

    private async ValueTask<JsonElement> CodexAccountsAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["action", "files", "ids", "all", "offset"]);
        CodexAccountsRequest? command;
        try { command = parameters?.Deserialize(ApiJsonContext.Default.CodexAccountsRequest); }
        catch (JsonException) { throw new HostCommandException("invalid_arguments", "Invalid Codex account parameters."); }
        if (command is null) throw new HostCommandException("invalid_arguments", "Account action is required.");
        return ToElement(await RequireDesktop().ManageCodexAccountsAsync(command, cancellationToken), ApiJsonContext.Default.CodexAccountsResult);
    }

    private async ValueTask<JsonElement> CockpitAccountsAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["action", "platform", "offset"]);
        CockpitAccountsRequest? command;
        try { command = parameters?.Deserialize(ApiJsonContext.Default.CockpitAccountsRequest); }
        catch (JsonException) { throw new HostCommandException("invalid_arguments", "Invalid Cockpit account options."); }
        if (command is null) throw new HostCommandException("invalid_arguments", "Account action is required.");
        return ToElement(await RequireDesktop().ManageCockpitAccountsAsync(command, cancellationToken), ApiJsonContext.Default.CockpitAccountsResult);
    }

    private async ValueTask<JsonElement> DockAccountDisplayAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["visibleTiers", "openOverflow", "provider"]);
        DockAccountDisplayRequest request;
        try { request = parameters?.Deserialize(ApiJsonContext.Default.DockAccountDisplayRequest) ?? new(); }
        catch (JsonException) { throw new HostCommandException("invalid_arguments", "Invalid dock account options."); }
        return ToElement(await RequireDesktop().ConfigureAccountDisplayAsync(request, cancellationToken), ApiJsonContext.Default.DockAccountDisplay);
    }

    private async ValueTask<JsonElement> OpenCodexImportsAsync(JsonElement? parameters, CancellationToken cancellationToken)
    {
        EnsureFields(parameters, []);
        await RequireDesktop().OpenCodexImportsAsync(cancellationToken);
        return ObjectElement(("requested", true));
    }

    private async ValueTask<JsonElement> RequestRefreshAsync(
        JsonElement? parameters,
        CancellationToken cancellationToken)
    {
        EnsureFields(parameters, ["reloadSettings"]);
        var reloadSettings = OptionalBoolean(parameters, "reloadSettings") ?? false;
        await RequireDesktop().RequestRefreshAsync(reloadSettings, cancellationToken);
        return ObjectElement(("requested", true), ("settingsReloaded", reloadSettings));
    }

    private async ValueTask<JsonElement> OpenSettingsAsync(CancellationToken cancellationToken)
    {
        await RequireDesktop().OpenSettingsAsync(cancellationToken);
        return ObjectElement(("requested", true));
    }

    private async ValueTask<JsonElement> RequestExitAsync(CancellationToken cancellationToken)
    {
        await RequireDesktop().RequestExitAsync(cancellationToken);
        return ObjectElement(("requested", true));
    }

    private IDesktopControl RequireDesktop() =>
        _desktop ?? throw new HostCommandException(
            "command_requires_desktop",
            "Command requires the desktop profile.");
}
