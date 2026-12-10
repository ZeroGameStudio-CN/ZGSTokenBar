using System.Diagnostics;
using System.Globalization;
using System.Reflection;
using System.Runtime.InteropServices;
using ZGSTokenBar.Builtins;
using ZGSTokenBar.Core;
using ZGSTokenBar.Host;
using ZGSTokenBar.PluginAdapters;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Transport.NamedPipe;

namespace ZGSTokenBar.App;

/// <summary>IDesktopControl: the CLI/named-pipe control surface, marshalled onto the UI thread.</summary>
internal sealed partial class QuotaApplicationContext
{
    public ValueTask<MiniState> GetMiniStateAsync(CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () => new MiniState(
                _bar.AreAllMiniAreasCollapsed,
                _bar.IsTaskbarDocked,
                ToUiBounds(_bar.Bounds),
                $"{_bar.Left},{_bar.Top}",
                _uiRevision,
                _bar.GetMiniAreaStates())
            {
                DockBlocks = _bar.GetDockBlockStates(),
            },
            cancellationToken));

    public ValueTask<MiniMutationResult> SetMiniCollapsedAsync(
        bool collapsed,
        long expectedUiRevision,
        CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () =>
            {
                if (expectedUiRevision != _uiRevision)
                {
                    throw HostCommandException.Conflict("ui", _uiRevision);
                }
                var before = _bar.Bounds;
                var previous = AppSettings.CopyMiniAreaLayouts(_settings.MiniAreaLayouts);
                if (_bar.GetMiniAreaStates().All(area => area.Collapsed == collapsed))
                {
                    return new MiniMutationResult(
                        _pluginHost.Describe().Revisions.Revision,
                        _uiRevision,
                        collapsed,
                        ToUiBounds(before),
                        ToUiBounds(before),
                        true,
                        true,
                        null,
                        null,
                        _bar.GetMiniAreaStates());
                }
                _bar.SetAllMiniAreasCollapsedFromCommand(collapsed);
                _settings.MiniAreaLayouts = AppSettings.CopyMiniAreaLayouts(_bar.MiniAreaLayouts);
                if (!TrySaveSettings(_settings))
                {
                    _settings.MiniAreaLayouts = previous;
                    _bar.SetMiniAreaLayouts(previous, preserveAnchor: true);
                    throw new IOException("Mini state could not be saved.");
                }
                _uiRevision++;
                var after = _bar.Bounds;
                return new MiniMutationResult(
                    _pluginHost.Describe().Revisions.Revision + 1,
                    _uiRevision,
                    collapsed,
                    ToUiBounds(before),
                    ToUiBounds(after),
                    before.Location == after.Location,
                    true,
                    null,
                    null,
                    _bar.GetMiniAreaStates());
            },
            cancellationToken));

    public ValueTask<MiniMutationResult> SetMiniAreaAsync(
        string areaId,
        bool? collapsed,
        int? width,
        long expectedUiRevision,
        CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () =>
            {
                if (expectedUiRevision != _uiRevision)
                {
                    throw HostCommandException.Conflict("ui", _uiRevision);
                }
                var currentArea = _bar.GetMiniAreaStates().FirstOrDefault(area =>
                    string.Equals(area.AreaId, areaId, StringComparison.Ordinal))
                    ?? throw new HostCommandException("area_not_found", "Mini area was not found.");
                if (width is { } requested
                    && (requested < currentArea.MinimumWidth || requested > currentArea.MaximumWidth))
                {
                    throw new HostCommandException("invalid_request", "width is outside the supported range.");
                }
                var before = _bar.Bounds;
                var previous = AppSettings.CopyMiniAreaLayouts(_settings.MiniAreaLayouts);
                var desiredCollapsed = collapsed ?? currentArea.Collapsed;
                var desiredWidth = width ?? currentArea.Width;
                if (currentArea.Collapsed == desiredCollapsed && currentArea.Width == desiredWidth)
                {
                    return new MiniMutationResult(
                        _pluginHost.Describe().Revisions.Revision,
                        _uiRevision,
                        _bar.AreAllMiniAreasCollapsed,
                        ToUiBounds(before),
                        ToUiBounds(before),
                        true,
                        true,
                        areaId,
                        currentArea.Width,
                        _bar.GetMiniAreaStates());
                }
                if (!_bar.SetMiniAreaFromCommand(areaId, collapsed, width))
                {
                    throw new HostCommandException("area_not_found", "Mini area was not found.");
                }
                _settings.MiniAreaLayouts = AppSettings.CopyMiniAreaLayouts(_bar.MiniAreaLayouts);
                if (!TrySaveSettings(_settings))
                {
                    _settings.MiniAreaLayouts = previous;
                    _bar.SetMiniAreaLayouts(previous, preserveAnchor: true);
                    throw new IOException("Mini area state could not be saved.");
                }
                _uiRevision++;
                var after = _bar.Bounds;
                var area = _bar.GetMiniAreaStates().First(item =>
                    string.Equals(item.AreaId, areaId, StringComparison.Ordinal));
                return new MiniMutationResult(
                    _pluginHost.Describe().Revisions.Revision + 1,
                    _uiRevision,
                    _bar.AreAllMiniAreasCollapsed,
                    ToUiBounds(before),
                    ToUiBounds(after),
                    before.Location == after.Location,
                    true,
                    areaId,
                    area.Width,
                    _bar.GetMiniAreaStates());
            },
            cancellationToken));

    public ValueTask<MiniMutationResult> MoveMiniAreaAsync(
        string areaId,
        string? beforeAreaId,
        long expectedUiRevision,
        CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () =>
            {
                if (expectedUiRevision != _uiRevision)
                {
                    throw HostCommandException.Conflict("ui", _uiRevision);
                }
                if (GlassDockBlockIds.DefaultOrder.Contains(areaId))
                {
                    return MoveDockBlock(areaId, beforeAreaId);
                }

                var reorderable = _bar.GetReorderableMiniAreaIds();
                if (!reorderable.Contains(areaId, StringComparer.Ordinal)
                    || (beforeAreaId is not null
                        && !string.Equals(beforeAreaId, areaId, StringComparison.Ordinal)
                        && !reorderable.Contains(beforeAreaId, StringComparer.Ordinal)))
                {
                    throw new HostCommandException("area_not_found", "Mini area was not found.");
                }

                var before = _bar.Bounds;
                var previous = AppSettings.CopyMiniAreaOrder(_settings.MiniAreaOrder);
                if (!_bar.MoveMiniAreaFromCommand(areaId, beforeAreaId))
                {
                    var current = _bar.GetMiniAreaStates().First(area =>
                        string.Equals(area.AreaId, areaId, StringComparison.Ordinal));
                    return new MiniMutationResult(
                        _pluginHost.Describe().Revisions.Revision,
                        _uiRevision,
                        _bar.AreAllMiniAreasCollapsed,
                        ToUiBounds(before),
                        ToUiBounds(before),
                        true,
                        true,
                        areaId,
                        current.Width,
                        _bar.GetMiniAreaStates());
                }

                _settings.MiniAreaOrder = AppSettings.CopyMiniAreaOrder(_bar.MiniAreaOrder);
                if (!TrySaveSettings(_settings))
                {
                    _settings.MiniAreaOrder = previous;
                    _bar.SetMiniAreaOrder(previous, preserveAnchor: true);
                    throw new IOException("Mini area order could not be saved.");
                }

                _uiRevision++;
                var after = _bar.Bounds;
                var area = _bar.GetMiniAreaStates().First(item =>
                    string.Equals(item.AreaId, areaId, StringComparison.Ordinal));
                return new MiniMutationResult(
                    _pluginHost.Describe().Revisions.Revision + 1,
                    _uiRevision,
                    _bar.AreAllMiniAreasCollapsed,
                    ToUiBounds(before),
                    ToUiBounds(after),
                    before.Location == after.Location,
                    true,
                    areaId,
                    area.Width,
                    _bar.GetMiniAreaStates());
            },
            cancellationToken));

    private MiniMutationResult MoveDockBlock(string blockId, string? beforeBlockId, bool showSaveError = false)
    {
        var blocks = _bar.GetDockBlockStates();
        var index = Array.FindIndex(blocks, block => block.BlockId == blockId);
        if (index < 0 || beforeBlockId is not null && !blocks.Any(block => block.BlockId == beforeBlockId))
        {
            throw new HostCommandException("area_not_found", "Dock block was not found.");
        }

        var nextBlockId = index + 1 < blocks.Length ? blocks[index + 1].BlockId : null;
        var changed = beforeBlockId != blockId && beforeBlockId != nextBlockId;
        var before = _bar.Bounds;
        if (changed)
        {
            var previous = _settings.DockBlockOrder;
            var order = GlassDockBlockIds.Normalize(previous).ToList();
            order.Remove(blockId);
            order.Insert(beforeBlockId is null ? order.Count : order.IndexOf(beforeBlockId), blockId);
            _settings.DockBlockOrder = [.. order];
            if (!TrySaveSettings(_settings, showSaveError))
            {
                _settings.DockBlockOrder = previous;
                throw new IOException("Dock block order could not be saved.");
            }
            _bar.SetDockBlockOrder(_settings.DockBlockOrder);
            _uiRevision++;
        }

        var after = _bar.Bounds;
        return new MiniMutationResult(_pluginHost.Describe().Revisions.Revision + (changed ? 1 : 0),
            _uiRevision, _bar.AreAllMiniAreasCollapsed, ToUiBounds(before), ToUiBounds(after),
            before.Location == after.Location, true, blockId, blocks[index].Bounds.Width, _bar.GetMiniAreaStates())
        {
            DockBlocks = changed ? _bar.GetDockBlockStates() : blocks,
        };
    }

    public async ValueTask<CodexHistoryExportChunk> ReadCodexHistoryAsync(CodexHistoryExportRequest request, CancellationToken cancellationToken)
    {
        var usage = await InvokeOnUiAsync(() => _cachedCodexTokenUsage, cancellationToken)
            ?? throw new HostCommandException("data_unavailable", "Retained usage has not been observed yet.");
        try
        {
            return await Task.Run(() =>
            {
                var period = request.Period switch { "today" => CodexHistoryPeriod.Today, "7d" => CodexHistoryPeriod.Days7,
                    "30d" => CodexHistoryPeriod.Days30, _ => CodexHistoryPeriod.Retained };
                var view = CodexConversationView.Create(usage, new(period, request.Model, request.Project, request.Search,
                    request.SortColumn, request.Descending), DateTimeOffset.UtcNow);
                var chunk = view.ReadCsvChunk(request.Offset, request.Snapshot);
                return new CodexHistoryExportChunk(chunk.Snapshot, chunk.NextOffset, chunk.TotalBytes, chunk.Data,
                    view.Rows.Count, view.ObservedCount, usage.CapturedAt, usage.PendingConversationCount);
            }, cancellationToken);
        }
        catch (CodexHistoryChangedException error) { throw new HostCommandException("data_changed", error.Message); }
        catch (ArgumentException) { throw new HostCommandException("invalid_request", "History export offset is invalid."); }
        catch (InvalidOperationException error) { throw new HostCommandException("export_limit", error.Message); }
    }

    public ValueTask<WindowInspection> InspectWindowAsync(CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () => new WindowInspection(
                !_bar.IsDisposed,
                Environment.ProcessId,
                Environment.ProcessPath,
                _bar.IsHandleCreated && !_bar.IsDisposed,
                ToUiBounds(_bar.ScreenBounds),
                _bar.IsHandleCreated && TaskbarEmbedding.IsTopmost(_bar.Handle),
                _bar.RenderDpi)
            {
                AppModuleId = typeof(QuotaApplicationContext).Module.ModuleVersionId.ToString(),
                CoreModuleId = typeof(CodexTokenUsageReader).Module.ModuleVersionId.ToString(),
                DataDirectory = _store.DataDirectory,
                TaskbarDocked = _bar.IsTaskbarDocked,
                Visible = _bar.Visible,
                NativeWindowHandle = _bar.IsHandleCreated ? (long)_bar.Handle : null,
                NativeVisible = _bar.IsHandleCreated && TaskbarEmbedding.IsVisible(_bar.Handle),
                EmbeddedInTaskbar = _bar.NativeTaskbarParentVerified,
                TaskbarEmbedStatus = _bar.TaskbarEmbedStatus,
                TaskbarLastEmbedFailure = _bar.TaskbarLastEmbedFailure,
                TaskbarFitRingCap = _bar.TaskbarFitRingCap,
                TaskbarUltraCompact = _bar.TaskbarUltraCompact,
                TaskbarLastDetachReason = _bar.TaskbarLastDetachReason,
                TaskbarLastDetachAt = _bar.TaskbarLastDetachAt,
                TaskbarLastDetachDetail = _bar.TaskbarLastDetachDetail,
                LastHealthCheckAt = _lastRuntimeHealthCheck,
                HealthIssues = _runtimeHealth.Issues,
                IntakeProcessingCount = _bar.DisplayedIntakeProcessingCount,
                RemoteSession = SystemInformation.TerminalServerSession,
                ObservedOutputTokensPerSecond = _bar.LiveMetrics.CurrentOutputRate,
                OutputRateCapturedAt = _bar.LiveMetrics.OutputRateCapturedAt,
                RecordedResponseAt = _bar.LiveMetrics.CurrentLiveRate?.RecordedAt,
                MeasuredOutputTokensPerSecond = _bar.LiveMetrics.LiveRate?.Measured,
                EstimatedOutputTokensPerSecond = _bar.LiveMetrics.LiveRate?.Estimated,
                OutputRateWindowSeconds = ObservedOutputRate.RecordedResponseMaxAgeSeconds,
                EstimatedOutputRateWindowSeconds = 3,
                GeneratingSessionCount = _bar.LiveMetrics.LiveRate?.Generating ?? 0,
                ToolsSessionCount = _bar.LiveMetrics.LiveRate?.Tools ?? 0,
                NetworkReceiveBytesPerSecond = _bar.LiveMetrics.CurrentNetworkReceive,
                NetworkSendBytesPerSecond = _bar.LiveMetrics.CurrentNetworkSend,
                NetworkUtilizationPercent = _bar.LiveMetrics.CurrentNetworkUtilizationPercent,
                NetworkCapturedAt = _bar.LiveMetrics.CapturedAt,
                NetworkInterfaceCount = _bar.LiveMetrics.NetworkInterfaces,
                NetworkReceivedTotalBytes = _bar.LiveMetrics.NetworkHistory?.ReceivedBytes,
                NetworkSentTotalBytes = _bar.LiveMetrics.NetworkHistory?.SentBytes,
                NetworkTotalBytes = _bar.LiveMetrics.NetworkHistory?.TotalBytes,
                NetworkHistorySince = _bar.LiveMetrics.NetworkHistory?.Since,
                NetworkHistorySavedAt = _bar.LiveMetrics.NetworkHistory?.SavedAt,
                NetworkHistorySaveFailed = _bar.LiveMetrics.NetworkHistorySaveFailed,
                DisplayedTokenTotal = _bar.DisplayedTokenTotal,
                SettingsVisible = _settingsDialog is { Visible: true },
                CodexImportVisible = _codexImportDialog is { Visible: true },
                SettingsFontsMatchLayout = _settingsDialog?.FontsMatchLayout,
                RouterVisible = _routerModule.Visible,
                IntakeVisible = ActiveIntakePanel is not null,
                IntakePinned = ActiveIntakePanel is { Pinned: true },
                IntakePanelBounds = ActiveIntakePanel is { } panel
                    ? new UiBounds(panel.Left, panel.Top, panel.Width, panel.Height) : null,
                VisibleCodexAccountCount = _bar.Visible ? _bar.VisibleCodexAccountCount : 0,
                DockAccountCounts = _bar.DockAccountCounts(),
                IntakeMiniBounds = _bar.Visible && _bar.HasIntakeCard && _bar.MiniPluginBounds(MiniAreaIds.Intake) is { } intakeBounds
                    ? new((int)intakeBounds.X, (int)intakeBounds.Y, (int)intakeBounds.Width, (int)intakeBounds.Height) : null,
                IntakeProjectCount = ActiveIntakePanel is IntakeObserverForm intake ? intake.Observation.Projects : 0,
                IntakeWorkItemCount = ActiveIntakePanel is IntakeObserverForm items ? items.Observation.Recent : 0,
                IntakeMode = ActiveIntakePanel is not null ? "work-items" : null,
                IntakeHistoryCount = ActiveIntakePanel is IntakeObserverForm history ? history.TriageRecordCount : 0,
                IntakeInFlightCount = _intakeLastSummary?.ProcessingCount ?? 0,
                IntakeServiceStatus = _intakeSummaryHealthy switch { true => "gateway_ok", false => "unavailable", null => null },
                IntakePendingReviewCount = _intakeLastSummary?.PendingAcceptance,
                IntakeProtectedArchiveCount = null,
                IntakeUnconfirmedCount = _intakeLastSummary?.Blocked,
                IntakeClosedHistoryCount = 0,
                IntakeObservedAt = _intakeLastSummary?.ObservedAt,
                DisplayedRouterQueuedCount = _bar.DisplayedRouterQueuedCount,
                DisplayedRouterState = _bar.DisplayedRouterState,
                RouterProjectKey = _routerModule.Snapshot?.ProjectKey,
                RouterRequestId = _routerModule.Snapshot is { } router ? ZGSTokenBar.Plugin.Router.RouterJson.Text(router.View, "requestId") : null,
                RouterObservedAt = _routerModule.Snapshot?.ReceivedAt,
                RecentConversationCount = _cachedCodexTokenUsage?.RecentTurns.Count ?? 0,
                PendingConversationCount = _cachedCodexTokenUsage?.PendingConversationCount ?? 0,
                ConversationCheckpointRestoredCount = _cachedCodexTokenUsage?.ConversationCheckpointRestoredCount ?? 0,
                ConversationRestoredBytes = _cachedCodexTokenUsage?.ConversationRestoredBytes ?? 0,
                ConversationScannedBytes = _cachedCodexTokenUsage?.ConversationScannedBytes ?? 0,
                ConversationCheckpointFailures = _cachedCodexTokenUsage?.ConversationCheckpointFailures ?? 0,
                LatestTurnOutputTokensPerSecond = _cachedCodexTokenUsage?.RecentTurns.FirstOrDefault()?.OutputTokensPerSecond,
                ConversationLiveRateTotal = _bar.LiveMetrics.CurrentOutputRate is null ? null
                    : _bar.LiveConversationsForAcceptance().Sum(turn => turn.LiveRate?.Measured ?? 0),
                ConversationLiveRateCount = _bar.LiveConversationsForAcceptance().Count(turn => turn.LiveRate is { HasRecordedResponse: true }),
                ObservedCodexInstanceNumbers = CodexConversationDisplay.Select(_cachedCodexTokenUsage?.RecentTurns ?? [],
                    _bar.LiveMetrics.LiveRate, DateTimeOffset.UtcNow, _snapshot).Select(turn => turn.InstanceNumber)
                    .Where(number => number > 0).Distinct().Order().ToArray(),
            },
            cancellationToken));

    public async ValueTask RequestRefreshAsync(
        bool reloadSettings,
        CancellationToken cancellationToken)
    {
        if (reloadSettings)
        {
            var reloaded = await Task.Run(() =>
            {
                if (!_store.TryLoad(out var settings))
                    throw new IOException("Settings are temporarily unavailable.");
                return settings;
            }, cancellationToken);
            await InvokeOnUiAsync(
                () =>
                {
                    ApplySettingsSnapshot(reloaded);
                    return true;
                },
                cancellationToken);
            await SyncPluginEnablementAsync(
                suppressErrors: false,
                cancellationToken);
        }

        await InvokeOnUiAsync(
            () =>
            {
                _ = RefreshAsync(userInitiated: true);
                return true;
            },
            cancellationToken);
    }

    public ValueTask OpenSettingsAsync(CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () =>
            {
                OpenSettings();
                return true;
            },
            cancellationToken));

    public ValueTask OpenCodexImportsAsync(CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(() => { QueueCodexImportPicker(); return true; }, cancellationToken));

    public ValueTask<DockAccountDisplay> ConfigureAccountDisplayAsync(DockAccountDisplayRequest request, CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(() =>
        {
            var previous = request.Provider switch
            {
                null or "codex" => _settings.CodexDockVisibleTiers,
                "antigravity" => _settings.AntigravityDockVisibleTiers,
                _ => throw new HostCommandException("invalid_arguments", "Choose Codex or Antigravity."),
            };
            var antigravity = request.Provider == "antigravity";
            var visibleTiers = previous;
            if (request.VisibleTiers is { } tiers)
            {
                visibleTiers = antigravity ? AntigravityDockTierFilter.Normalize(tiers) : CodexDockTierFilter.Normalize(tiers);
                if (visibleTiers.Length != tiers.Length)
                    throw new HostCommandException("invalid_arguments", "Unknown or repeated subscription tier.");
                if (!visibleTiers.SequenceEqual(previous))
                {
                    SetTiers(visibleTiers);
                    if (!TrySaveSettings(_settings))
                    {
                        SetTiers(previous);
                        throw new HostCommandException("settings_write_failed", "Could not save display tiers.");
                    }
                    _bar.ApplySettings(_settings);
                }
            }
            var overflow = _bar.ConfigureGlassOverflow(request.OpenOverflow);
            return new DockAccountDisplay(visibleTiers.ToArray(), overflow.Mode, overflow.Hidden) { Provider = request.Provider };

            void SetTiers(string[] next)
            {
                if (antigravity) _settings.AntigravityDockVisibleTiers = next;
                else _settings.CodexDockVisibleTiers = next;
            }
        }, cancellationToken));

    public async ValueTask<CodexAccountsResult> ManageCodexAccountsAsync(CodexAccountsRequest request, CancellationToken cancellationToken)
    {
        try
        {
            var snapshot = request.Action == "quota" ? await InvokeOnUiAsync(() => _snapshot, cancellationToken) : null;
            var result = await Task.Run(() => CodexAccountsCommands.Execute(_store.DataDirectory, request, snapshot, cancellationToken), cancellationToken);
            if (result.Changed == 0 && request.Action != "sync") return result;
            var scheduled = await InvokeOnUiAsync(() =>
            {
                if (_quitting || !_settings.IsEnabled(ProviderKind.Codex)) return false;
                _ = RefreshAsync(forceProviderRefresh: true, codexOnly: true, importsChanged: result.Changed > 0);
                return true;
            }, CancellationToken.None);
            return result with { RefreshRequested = scheduled };
        }
        catch (CodexAccountsException error) { throw new HostCommandException(error.Code, error.Message); }
    }

    private readonly CockpitAccountSync _cockpitAccounts;

    public async ValueTask<CockpitAccountsResult> ManageCockpitAccountsAsync(CockpitAccountsRequest request, CancellationToken cancellationToken)
    {
        try
        {
            if (request.Action == "list") return _cockpitAccounts.List(request.Platform, request.Offset);
            if (request.Action != "sync" || request.Platform is not null || request.Offset != 0)
                throw new CockpitAccountsException("invalid_arguments", "Sync reads every Cockpit account library.");

            var result = await Task.Run(() => _cockpitAccounts.SyncAsync(cancellationToken), cancellationToken);
            await InvokeOnUiAsync(() =>
            {
                _otherToolsModule.Publish();
                return true;
            }, CancellationToken.None);

            if (result.Platforms.All(platform => platform.Platform != "codex" || platform.Total == 0)) return result;
            try
            {
                await ManageCodexAccountsAsync(new("sync", All: true), CancellationToken.None);
                return result with { CodexSyncStatus = "synced" };
            }
            catch (HostCommandException error)
            {
                return result with { CodexSyncStatus = error.Code };
            }
        }
        catch (CockpitAccountsException error) { throw new HostCommandException(error.Code, error.Message); }
    }

    public ValueTask SetRouterVisibleAsync(bool visible, CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(() => { _routerModule.SetVisible(visible); return true; }, cancellationToken));

    public ValueTask SetIntakeVisibleAsync(bool visible, CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(() =>
        {
            if (visible) ShowIntakeObserver();
            else _bar.HidePluginPopover(MiniAreaIds.Intake);
            return true;
        }, cancellationToken));

    public ValueTask RequestExitAsync(CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () =>
            {
                // Yield briefly so the named-pipe server finishes flushing the JSON reply before Quit disposes it.
                _ = Task.Delay(60).ContinueWith(_ =>
                {
                    if (_bar.IsDisposed) return;
                    try { _bar.BeginInvoke(Quit); }
                    catch (InvalidOperationException) { }
                }, TaskScheduler.Default);
                return true;
            },
            cancellationToken));

    private Task<T> InvokeOnUiAsync<T>(Func<T> action, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        if (!_bar.InvokeRequired) return Task.FromResult(action());
        var completion = new TaskCompletionSource<T>(TaskCreationOptions.RunContinuationsAsynchronously);
        try
        {
            _bar.BeginInvoke(() =>
            {
                if (cancellationToken.IsCancellationRequested)
                {
                    completion.TrySetCanceled(cancellationToken);
                    return;
                }
                try { completion.TrySetResult(action()); }
                catch (Exception exception) { completion.TrySetException(exception); }
            });
        }
        catch (InvalidOperationException)
        {
            completion.TrySetException(new HostCommandException(
                "app_not_running",
                "ZGSTokenBar is shutting down.",
                true));
        }
        return completion.Task;
    }

    private static UiBounds ToUiBounds(Rectangle bounds) =>
        new(bounds.X, bounds.Y, bounds.Width, bounds.Height);
}
