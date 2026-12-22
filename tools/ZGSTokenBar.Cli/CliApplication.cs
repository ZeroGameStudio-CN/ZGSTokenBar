using System.Diagnostics;
using System.Globalization;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Transport.NamedPipe;

namespace ZGSTokenBar.Cli;

internal static partial class CliApplication
{
    private const string ActivationEventName = @"Local\ZGSTokenBar.App.Activate";

    public static async Task<int> RunAsync(string[] args)
    {
        var parsed = CliArguments.Parse(args);
        if (parsed.Error is not null)
        {
            CliOutput.Write(parsed.Json, "launcher", null, new("invalid_arguments", parsed.Error));
            return 2;
        }

        try
        {
            return await DispatchAsync(parsed);
        }
        catch (OperationCanceledException)
        {
            CliOutput.Write(parsed.Json, parsed.CommandText, null, new("timeout", "Operation timed out.", true));
            return 3;
        }
        catch
        {
            CliOutput.Write(parsed.Json, parsed.CommandText, null, new("internal", "Command failed."));
            return 4;
        }
    }

    private static async Task<int> DispatchAsync(CliArguments commandLine)
    {
        var command = commandLine.Command;
        var commandArgs = commandLine.Arguments;
        if (command is "settings") return OpenSettingsAlias(commandLine.Json);
        if (command is "status") return PrintStatusAlias(commandLine.Json);
        if (command is "ai-gateway") return await AiGatewayCommandAsync(commandArgs, commandLine.Json);
        if (command is "version") return PrintVersion(commandLine.Json);
        if (command is "help" or "h" or "?") return PrintHelp(commandLine.Json);

        return command switch
        {
            "app" => await AppCommandAsync(commandArgs, commandLine),
            "api" => await ApiCommandAsync(commandArgs, commandLine),
            "config" => await ConfigCommandAsync(commandArgs, commandLine),
            "plugin" => await PluginCommandAsync(commandArgs, commandLine),
            "mini" => await MiniCommandAsync(commandArgs, commandLine),
            "window" => await WindowCommandAsync(commandArgs, commandLine),
            "router" => await RouterCommandAsync(commandArgs, commandLine),
            "codex-usage" => await CodexHistoryCommandAsync(commandArgs, commandLine),
            "codex-accounts" => await CodexAccountsCommandAsync(commandArgs, commandLine),
            "cockpit-accounts" => await CockpitAccountsCommandAsync(commandArgs, commandLine),
            _ => CliOutput.Unknown(commandLine.CommandText, commandLine.Json),
        };
    }

    private static async Task<int> RouterCommandAsync(string[] commandArgs, CliArguments options)
    {
        var action = commandArgs.Length == 0 ? "show" : commandArgs[0].ToLowerInvariant();
        if (action is "help" or "--help" or "-h" or "h" or "?")
        {
            if (commandArgs.Length > 1) return CliOutput.Invalid(options.Json, "router help", "Unexpected help arguments.");
            const string usage = "router show|hide|verify|history|details|projects|project <key|all>";
            const string clear = "router project all  Clear the project filter and keep the date range and detail mode.";
            return CliOutput.Result(
                options.Json,
                "router help",
                JsonSerializer.SerializeToElement(new CliHelp("ZGSTokenBar Router", [usage, clear]), CliJsonContext.Default.CliHelp),
                usage + Environment.NewLine + clear);
        }
        if (action.StartsWith('-'))
            return CliOutput.Invalid(options.Json, "router", "Unknown router option. Use router help.");
        if (action == "verify")
            return commandArgs.Length == 1
                ? await RouterVerifyCommandAsync(options)
                : CliOutput.Invalid(options.Json, "router verify", "router verify takes no arguments.");
        if (action == "projects")
            return commandArgs.Length == 1
                ? await RouterProjectsAsync(options)
                : CliOutput.Invalid(options.Json, "router projects", "router projects takes no arguments.");
        if (action == "project")
        {
            if (commandArgs.Length != 2 || (commandArgs[1] != "all" && !RouterJson.IsHex(commandArgs[1], 64)))
                return CliOutput.Invalid(options.Json, "router project", "Use a key from router projects or all.");
            return await UnaryAsync("router project", "ui.router.setVisible", RouterParameters(action, commandArgs[1]), options);
        }
        if (action is not ("show" or "hide" or "history" or "details") || commandArgs.Length > 1)
            return CliOutput.Unknown("router " + action, options.Json);
        return await UnaryAsync("router " + action, "ui.router.setVisible", RouterParameters(action), options);
    }

    internal static JsonElement RouterParameters(string action, string? project = null)
    {
        using var buffer = new MemoryStream();
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartObject();
            writer.WriteBoolean("visible", action != "hide");
            if (action == "history") writer.WriteBoolean("history", true);
            if (action == "details") writer.WriteBoolean("details", true);
            if (action == "project") writer.WriteString("projectKey", project);
            writer.WriteEndObject();
        }
        using var parameters = JsonDocument.Parse(buffer.ToArray());
        return parameters.RootElement.Clone();
    }

    private static async Task<int> RouterProjectsAsync(CliArguments options)
    {
        using var client = new RouterMonitorClient();
        using var timeout = new CancellationTokenSource(options.Timeout);
        try
        {
            var catalog = await client.ReadAsync("api/projects", timeout.Token);
            if (catalog.ValueKind != JsonValueKind.Array || catalog.GetArrayLength() > 128)
                throw new InvalidDataException();
            var lines = new List<string>();
            using var buffer = new MemoryStream();
            using (var writer = new Utf8JsonWriter(buffer))
            {
                writer.WriteStartArray();
                foreach (var item in catalog.EnumerateArray())
                {
                    var key = RouterJson.Text(item, "key");
                    var name = RouterJson.Text(item, "name");
                    if (!RouterJson.IsHex(key, 64)) throw new InvalidDataException();
                    lines.Add($"{key}  {name}");
                    writer.WriteStartObject();
                    writer.WriteString("key", key);
                    writer.WriteString("name", name);
                    writer.WriteEndObject();
                }
                writer.WriteEndArray();
            }
            using var projects = JsonDocument.Parse(buffer.ToArray());
            return CliOutput.Result(options.Json, "router projects", projects.RootElement, string.Join(Environment.NewLine, lines));
        }
        catch (Exception error) when (error is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException)
        {
            CliOutput.Write(options.Json, "router projects", null, new("router_monitor_unavailable", "Cannot load the registered Router projects.", true));
            return 3;
        }
    }

    private static async Task<int> RouterVerifyCommandAsync(CliArguments options)
    {
        using var client = new RouterMonitorClient();
        using var timeout = new CancellationTokenSource(options.Timeout);
        try
        {
            var payload = await client.ReadVerifyOverviewAsync(timeout.Token);
            var now = DateTimeOffset.UtcNow;
            if (!VerifyQueue.Available(payload, now))
                return CliOutput.Result(options.Json, "router verify", payload, "验证池状态未确认");
            var counts = RouterJson.Field(payload, "counts");
            var pool = VerifyPoolStatus.Read(payload);
            var daemonPid = RouterJson.Number(payload, "daemonPid") is { } pid ? ((int)pid).ToString(CultureInfo.InvariantCulture) : "—";
            var lines = new List<string>
            {
                $"Verify/Submit Router: available (daemonPid={daemonPid})",
                $"Queue: queued={RouterJson.Integer(counts, "queued")} active={pool.Running} blocked={pool.BlockedSlots} completed={RouterJson.Integer(counts, "completed")} failed={RouterJson.Integer(counts, "failed")} cancelled={RouterJson.Integer(counts, "cancelled")}",
            };
            if (pool.Limit > 0)
                lines.Add($"Dispatch: limit={pool.Limit} testLimit={pool.TestLimit} pressure={pool.Pressure} gateWaiting={pool.GateWaiting} cleanupWaiting={pool.CleanupWaiting}");
            foreach (var slot in RouterJson.Rows(payload, "slots"))
            {
                var id = RouterJson.Text(slot, "slotId");
                var label = RouterJson.Text(slot, "displayLabel");
                var mode = RouterJson.Text(slot, "editorMode");
                var state = RouterJson.Text(slot, "state");
                var cs = RouterJson.Number(slot, "loadedChangeset") is { } c ? $"cs:{(int)c}" : "—";
                var pending = RouterJson.Integer(slot, "pendingCount");
                var edPid = RouterJson.Number(slot, "editorPid") is { } ep ? $"pid={(int)ep}" : "stopped";
                var name = label.Length > 0 ? $"{label} ({id})" : id;
                lines.Add($"  {name} [{mode}] {state} {cs} pending={pending} ({edPid})");
            }
            foreach (var item in VerifyQueue.Read(payload, now))
                lines.Add($"  [{item.Priority}] {item.Target} · {item.Task} · {item.Reason} · 已等 {item.Wait}");
            var recent = VerifyHistory.Read(payload, now);
            if (recent.Count > 0)
            {
                lines.Add($"Recent ({recent.Count}):");
                foreach (var item in recent.Take(5))
                {
                    var dur = item.ExecutionSeconds is { } sec ? $"{sec:0.#}s" : "—";
                    var extra = item.LandedChangeset is { } cs ? $"cs:{cs}"
                        : item.ReasonCode.Length > 0 ? item.ReasonCode
                        : item.VerifyOnly ? "verify-only" : "";
                    var suffix = extra.Length > 0 ? $" ({extra})" : "";
                    lines.Add($"  {item.SubmittedLocal:MM-dd HH:mm} [{item.Outcome}] {item.Task} · {dur}{suffix}");
                }
            }
            return CliOutput.Result(options.Json, "router verify", payload, string.Join(Environment.NewLine, lines));
        }
        catch (RouterMonitorHttpException error)
        {
            CliOutput.Write(options.Json, "router verify", null, new("router_verify_unavailable", error.UserMessage, true));
            return 3;
        }
        catch (Exception error) when (error is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException)
        {
            CliOutput.Write(options.Json, "router verify", null, new("router_monitor_unavailable", "Router monitor at 127.0.0.1:18761 is unavailable.", true));
            return 3;
        }
    }

    private static async Task<int> AppCommandAsync(string[] commandArgs, CliArguments options)
    {
        var subcommand = Subcommand(commandArgs, "status");
        if (options.Profile == "headless")
        {
            CliOutput.Write(options.Json, $"app {subcommand}", null,
                new("command_requires_desktop", "App commands require the desktop profile."));
            return 4;
        }
        return subcommand switch
        {
            "status" => await AppStatusAsync(options),
            "settings" => await AppSettingsAsync(options),
            "refresh" => await UnaryAsync("app refresh", "app.requestRefresh", null, options),
            "quit" => await UnaryAsync("app quit", "app.requestExit", null, options),
            _ => CliOutput.Unknown($"app {subcommand}", options.Json),
        };
    }

    private static async Task<int> AppStatusAsync(CliArguments options)
    {
        var response = await InvokeApiAsync("host.describe", null, options);
        if (response.Ok)
        {
            var hostResultPayload = response.Result;
            var processId = hostResultPayload is JsonElement hostResult ? ProcessId(hostResult) : null;
            if (hostResultPayload is JsonElement hostResultValue)
            {
                hostResultPayload = AddRunningBuildIdentity(hostResultValue);
            }
            CliOutput.Write(
                options.Json,
                "app status",
                hostResultPayload,
                null,
                processId is int pid
                    ? $"ZGSTokenBar is running (PID {pid})."
                    : "ZGSTokenBar status is available.");
            return 0;
        }

        var status = ProcessStatus();
        var result = JsonSerializer.SerializeToElement(
            new AppProcessStatus(
                status.Running,
                status.Pid,
                status.Executable,
                false,
                status.DataDirectory,
                status.BuildId),
            CliJsonContext.Default.AppProcessStatus);
        CliOutput.Write(
            options.Json,
            "app status",
            result,
            null,
            status.Running
                ? $"ZGSTokenBar is running without API support (PID {status.Pid})."
                : "ZGSTokenBar is not running.");
        return 0;
    }

    private static async Task<int> AppSettingsAsync(CliArguments options)
    {
        var response = await InvokeApiAsync("app.openSettings", null, options);
        if (response.Ok)
        {
            CliOutput.Write(options.Json, "app settings", response.Result, null, "Settings request sent.");
            return 0;
        }
        return OpenSettingsCanonical(options.Json);
    }

    private static async Task<int> ApiCommandAsync(string[] commandArgs, CliArguments options)
    {
        var subcommand = Subcommand(commandArgs, "describe");
        return subcommand == "describe"
            ? await UnaryAsync("api describe", "host.describe", null, options)
            : CliOutput.Unknown($"api {subcommand}", options.Json);
    }

    private static async Task<int> PluginCommandAsync(string[] commandArgs, CliArguments options)
    {
        var subcommand = Subcommand(commandArgs, "list");
        if (subcommand == "list")
        {
            if (options.Profile == "desktop")
            {
                var live = await InvokeApiAsync("plugin.list", null, options);
                if (live.Ok) return CliOutput.Result(options.Json, "plugin list", live.Result ?? CliOutput.EmptyObject());
                if (live.Error?.Code != "app_not_running") return WriteApiFailure("plugin list", options.Json, live);
            }
            var modules = ModuleCatalog.ListFor(new AppSettingsStore().Load());
            return CliOutput.Result(options.Json, "plugin list",
                JsonSerializer.SerializeToElement(modules, ApiJsonContext.Default.ModuleStatusArray));
        }
        if (subcommand is "enable" or "disable")
        {
            var moduleId = Positional(commandArgs, 1);
            if (moduleId is null) return CliOutput.Invalid(options.Json, $"plugin {subcommand}", "Module ID is required.");
            var enabled = subcommand == "enable";
            if (options.Profile == "headless")
            {
                if (ProcessStatus().Running)
                {
                    CliOutput.Write(options.Json, $"plugin {subcommand}", null,
                        new("app_running", "Stop ZGSTokenBar before changing headless configuration."));
                    return 4;
                }
                if (!ModuleCatalog.TryFind(moduleId, out var entry))
                {
                    CliOutput.Write(options.Json, $"plugin {subcommand}", null, new("plugin_not_found", "Module was not found."));
                    return 4;
                }
                if (!enabled && entry.Required)
                {
                    CliOutput.Write(options.Json, "plugin disable", null, new("plugin_required", "Required module cannot be disabled."));
                    return 4;
                }
                var store = new AppSettingsStore();
                var settings = store.Load();
                settings.SetPluginEnabled(moduleId, enabled);
                store.Save(settings);
                return CliOutput.Result(options.Json, $"plugin {subcommand}",
                    CliOutput.ObjectElement(("pluginId", moduleId), ("enabled", enabled)));
            }
            return await UnaryAsync(
                $"plugin {subcommand}",
                "plugin.setEnabled",
                CliOutput.ObjectElement(("pluginId", moduleId), ("enabled", enabled)),
                options);
        }
        return CliOutput.Unknown($"plugin {subcommand}", options.Json);
    }

    private static async Task<int> MiniCommandAsync(string[] commandArgs, CliArguments options)
    {
        if (commandArgs.Length > 0 && string.Equals(commandArgs[0], "tiers", StringComparison.OrdinalIgnoreCase))
            return await MiniTiersAsync(commandArgs[1..], options);
        if (options.Profile == "headless")
        {
            CliOutput.Write(options.Json, "mini", null,
                new("command_requires_desktop", "Mini commands require the desktop profile."));
            return 4;
        }
        var subcommand = Subcommand(commandArgs, "status");
        if (subcommand == "overflow")
        {
            const string command = "mini overflow";
            var mode = commandArgs.Length == 1 ? "status" : commandArgs[1];
            if (commandArgs.Length > 2 || mode is not ("status" or "expand" or "collapse"))
                return CliOutput.Invalid(options.Json, command, "Use mini overflow status, expand or collapse.");
            var request = new DockAccountDisplayRequest(OpenOverflow: mode == "status" ? null : mode == "expand");
            return await UnaryAsync(command + " " + mode, "ui.dock.accountDisplay",
                JsonSerializer.SerializeToElement(request, ApiJsonContext.Default.DockAccountDisplayRequest), options);
        }
        if (subcommand == "status")
        {
            return await UnaryAsync("mini status", "ui.mini.get", null, options);
        }
        if (subcommand is not ("collapse" or "expand" or "toggle" or "width" or "move"))
        {
            return CliOutput.Unknown($"mini {subcommand}", options.Json);
        }
        var areaId = Positional(commandArgs, 1);
        var widthText = Positional(commandArgs, 2);
        var beforeAreaId = subcommand == "move" ? widthText : null;
        if (subcommand == "move" && areaId is null)
        {
            CliOutput.Write(
                options.Json,
                "mini move",
                null,
                new("invalid_request", "Usage: mini move <area-id> [before-area-id]."));
            return 4;
        }
        if (subcommand == "width"
            && (areaId is null || !int.TryParse(
                widthText,
                NumberStyles.Integer,
                CultureInfo.InvariantCulture,
                out _)))
        {
            CliOutput.Write(
                options.Json,
                "mini width",
                null,
                new("invalid_request", "Usage: mini width <area-id> <logical-px>."));
            return 4;
        }
        var currentResponse = await InvokeApiAsync("ui.mini.get", null, options);
        if (!currentResponse.Ok) return WriteApiFailure($"mini {subcommand}", options.Json, currentResponse);
        var current = currentResponse.Result?.Deserialize(ApiJsonContext.Default.MiniState)
            ?? throw new InvalidDataException();
        var area = areaId is null
            ? null
            : current.Areas.FirstOrDefault(item => string.Equals(item.AreaId, areaId, StringComparison.Ordinal));
        var movingDockBlock = subcommand == "move" && current.DockBlocks.Any(block => block.BlockId == areaId);
        if (areaId is not null && area is null && !movingDockBlock)
        {
            CliOutput.Write(
                options.Json,
                $"mini {subcommand}",
                null,
                new("area_not_found", "Mini area was not found."));
            return 4;
        }
        if (beforeAreaId is not null && !(movingDockBlock
            ? current.DockBlocks.Any(block => block.BlockId == beforeAreaId)
            : current.Areas.Any(item => string.Equals(item.AreaId, beforeAreaId, StringComparison.Ordinal))))
        {
            CliOutput.Write(
                options.Json,
                "mini move",
                null,
                new("area_not_found", "Mini area was not found."));
            return 4;
        }
        var collapsed = subcommand switch
        {
            "collapse" => true,
            "expand" => false,
            "toggle" => !(area?.Collapsed ?? current.Collapsed),
            _ => (bool?)null,
        };
        var width = subcommand == "width"
            ? int.Parse(widthText!, NumberStyles.Integer, CultureInfo.InvariantCulture)
            : (int?)null;
        return await UnaryAsync(
            $"mini {subcommand}",
            subcommand == "move"
                ? "ui.mini.moveArea"
                : areaId is null
                    ? "ui.mini.setCollapsed"
                    : "ui.mini.setArea",
            subcommand == "move"
                ? CliOutput.ObjectElement(
                    ("areaId", areaId),
                    ("beforeAreaId", beforeAreaId),
                    ("expectedUiRevision", current.UiRevision))
                : areaId is null
                ? CliOutput.ObjectElement(
                    ("collapsed", collapsed),
                    ("expectedUiRevision", current.UiRevision))
                : CliOutput.ObjectElement(
                    ("areaId", areaId),
                    ("collapsed", collapsed),
                    ("width", width),
                    ("expectedUiRevision", current.UiRevision)),
            options);
    }

    private static async Task<int> WindowCommandAsync(string[] commandArgs, CliArguments options)
    {
        var subcommand = Subcommand(commandArgs, "inspect");
        return subcommand == "inspect"
            ? await UnaryAsync("window inspect", "window.inspect", null, options)
            : CliOutput.Unknown($"window {subcommand}", options.Json);
    }

    private static async Task<int> UnaryAsync(
        string command,
        string method,
        JsonElement? parameters,
        CliArguments options)
    {
        if (options.Profile == "headless")
        {
            CliOutput.Write(options.Json, command, null,
                new("command_requires_desktop", "Command requires the desktop profile."));
            return 4;
        }
        var response = await InvokeApiAsync(method, parameters, options);
        if (!response.Ok) return WriteApiFailure(command, options.Json, response);
        return CliOutput.Result(options.Json, command, response.Result ?? CliOutput.EmptyObject());
    }

    private static ValueTask<ApiResponseEnvelope> InvokeApiAsync(
        string method,
        JsonElement? parameters,
        CliArguments options) =>
        new ZgsNamedPipeClient().InvokeAsync(
            Request(method, parameters),
            options.Timeout,
            CancellationToken.None);

    private static ApiRequestEnvelope Request(string method, JsonElement? parameters) =>
        new(1, Guid.NewGuid().ToString("N"), method, parameters);

    private static int WriteApiFailure(string command, bool asJson, ApiResponseEnvelope response)
    {
        var error = response.Error is null
            ? new CliError("internal", "Command failed.")
            : new CliError(
                response.Error.Code,
                response.Error.Message,
                response.Error.Retryable,
                response.Error.Details);
        CliOutput.Write(asJson, command, null, error);
        return error.Code switch
        {
            "invalid_request" or "unknown_method" or "api_version_unsupported" => 2,
            _ when AccountArgumentError(error.Code) => 2,
            "app_not_running" or "timeout" => 3,
            "state_conflict" or "data_changed" => 5,
            "credential_required" or "credential_forbidden" or "trust_failed" => 6,
            _ => 4,
        };
    }

    private static CliStatus ProcessStatus()
    {
        var store = new AppSettingsStore();
        var defaultDataDirectory = Path.GetFullPath(Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
            "ZGSTokenBar"));
        var targetDataDirectory = Path.GetFullPath(store.DataDirectory);
        var isolatedDataRoot = !string.Equals(
            targetDataDirectory.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar),
            defaultDataDirectory.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar),
            StringComparison.OrdinalIgnoreCase);

        if (isolatedDataRoot)
        {
            var inspected = TryInspectRunningWindowForDataDirectory(targetDataDirectory);
            return new(
                "ZGSTokenBar",
                ProductVersion(),
                inspected is not null,
                inspected?.ProcessId,
                inspected?.Executable,
                store.DataDirectory,
                BuildIdForExecutable(inspected?.Executable));
        }

        var processes = Process.GetProcessesByName("ZGSTokenBar");
        try
        {
            var expectedPath = Path.GetFullPath(ApplicationPath());
            var hasExpectedPath = File.Exists(expectedPath);
            var running = hasExpectedPath
                ? processes
                    .OrderBy(process => process.Id)
                    .FirstOrDefault(process => string.Equals(
                        ProcessExecutable(process.Id),
                        expectedPath,
                        StringComparison.OrdinalIgnoreCase))
                : processes
                    .OrderBy(process => process.Id)
                    .FirstOrDefault();
            var executable = running is null ? null : ProcessExecutable(running.Id);
            return new(
                "ZGSTokenBar",
                ProductVersion(),
                running is not null,
                running?.Id,
                executable,
                store.DataDirectory,
                BuildIdForExecutable(executable));
        }
        finally
        {
            foreach (var process in processes) process.Dispose();
        }
    }

    private static WindowInspection? TryInspectRunningWindowForDataDirectory(string targetDataDirectory)
    {
        try
        {
            var response = new ZgsNamedPipeClient()
                .InvokeAsync(Request("window.inspect", null), TimeSpan.FromMilliseconds(350))
                .AsTask()
                .GetAwaiter()
                .GetResult();
            if (!response.Ok || response.Result is not JsonElement payload) return null;
            var inspection = payload.Deserialize(ApiJsonContext.Default.WindowInspection);
            if (inspection is null || string.IsNullOrWhiteSpace(inspection.DataDirectory)) return null;
            var liveDir = Path.GetFullPath(inspection.DataDirectory)
                .TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
            var expectedDir = targetDataDirectory
                .TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
            return string.Equals(liveDir, expectedDir, StringComparison.OrdinalIgnoreCase)
                ? inspection
                : null;
        }
        catch
        {
            return null;
        }
    }

    private static int? ProcessId(JsonElement result)
    {
        if (result.ValueKind != JsonValueKind.Object
            || !result.TryGetProperty("processId", out var value)
            || !value.TryGetInt32(out var processId))
        {
            return null;
        }
        return processId;
    }

    private static JsonElement AddRunningBuildIdentity(JsonElement result)
    {
        if (result.ValueKind != JsonValueKind.Object) return result;
        var executable = ProcessExecutable(ProcessId(result));
        var buildId = BuildIdForExecutable(executable);
        using var stream = new MemoryStream();
        using (var writer = new Utf8JsonWriter(stream))
        {
            writer.WriteStartObject();
            foreach (var property in result.EnumerateObject())
            {
                if (property.NameEquals("executable") || property.NameEquals("buildId")) continue;
                property.WriteTo(writer);
            }
            if (executable is null) writer.WriteNull("executable");
            else writer.WriteString("executable", executable);
            if (buildId is null) writer.WriteNull("buildId");
            else writer.WriteString("buildId", buildId);
            writer.WriteEndObject();
        }
        using var document = JsonDocument.Parse(stream.ToArray());
        return document.RootElement.Clone();
    }

    private static string? ProcessExecutable(int? processId)
    {
        if (processId is not int value || value <= 0) return null;
        try
        {
            using var process = Process.GetProcessById(value);
            return process.MainModule?.FileName;
        }
        catch (Exception exception) when (
            exception is ArgumentException
                or InvalidOperationException
                or NotSupportedException
                or UnauthorizedAccessException
                or System.ComponentModel.Win32Exception
                or System.Security.SecurityException)
        {
            return null;
        }
    }

    private static string? BuildIdForExecutable(string? executable)
    {
        if (string.IsNullOrWhiteSpace(executable)) return null;
        var directory = Path.GetDirectoryName(executable);
        var artifact = string.IsNullOrWhiteSpace(directory)
            ? executable
            : ApplicationArtifactPath(directory, executable);
        return BuildIdForArtifact(artifact);
    }

    private static string? BuildIdForArtifact(string? artifactPath)
    {
        if (string.IsNullOrWhiteSpace(artifactPath)) return null;
        try
        {
            using var stream = File.OpenRead(artifactPath);
            return Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant();
        }
        catch (Exception exception) when (
            exception is IOException
                or UnauthorizedAccessException
                or ArgumentException
                or NotSupportedException
                or System.Security.SecurityException
                or CryptographicException)
        {
            return null;
        }
    }

    private static string CandidateApplicationPath() =>
        ApplicationArtifactPath(
            AppContext.BaseDirectory,
            Path.Combine(AppContext.BaseDirectory, "ZGSTokenBar.exe"));

    private static string ApplicationArtifactPath(string directory, string fallbackPath)
    {
        var libraryPath = Path.Combine(directory, "ZGSTokenBar.dll");
        return File.Exists(libraryPath) ? libraryPath : fallbackPath;
    }

    private static string ProductVersion()
    {
        var applicationPath = ApplicationPath();
        var version = File.Exists(applicationPath)
            ? FileVersionInfo.GetVersionInfo(applicationPath).ProductVersion
            : Assembly.GetExecutingAssembly()
                .GetCustomAttribute<AssemblyInformationalVersionAttribute>()
                ?.InformationalVersion;
        return (version ?? "unknown").Split('+', 2)[0];
    }

    private static string ApplicationPath() => Path.Combine(AppContext.BaseDirectory, "ZGSTokenBar.exe");

    private static string Subcommand(string[] values, string fallback) =>
        values.FirstOrDefault(value => !value.StartsWith("--", StringComparison.Ordinal))
            ?.ToLowerInvariant() ?? fallback;

    private static string? Positional(string[] values, int position) =>
        values.Where(value => !value.StartsWith("--", StringComparison.Ordinal))
            .Skip(position)
            .FirstOrDefault();

    private static string? Option(string[] values, string name)
    {
        var index = Array.FindIndex(values, value => string.Equals(value, name, StringComparison.OrdinalIgnoreCase));
        return index >= 0 && index + 1 < values.Length ? values[index + 1] : null;
    }

    private static int? IntOption(string[] values, string name) =>
        int.TryParse(Option(values, name), out var value) ? value : null;

    private static CancellationTokenSource ConsoleCancellation()
    {
        var cancellation = new CancellationTokenSource();
        Console.CancelKeyPress += (_, eventArgs) =>
        {
            eventArgs.Cancel = true;
            cancellation.Cancel();
        };
        return cancellation;
    }
}
