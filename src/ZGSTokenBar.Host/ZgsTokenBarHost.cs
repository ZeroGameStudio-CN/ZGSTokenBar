using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading.Channels;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Host;

public sealed partial class ZgsTokenBarHost : IAsyncDisposable
{
    private readonly object _sync = new();
    private readonly IReadOnlyList<IZgsPlugin> _plugins;
    private readonly Dictionary<string, IZgsPlugin> _pluginsById;
    private readonly Dictionary<string, bool> _enabled;
    private readonly Dictionary<string, PluginDataSnapshot> _data = new(StringComparer.Ordinal);
    private readonly Dictionary<string, long> _dataRevisions = new(StringComparer.Ordinal);
    private readonly Dictionary<string, SemaphoreSlim> _refreshGates = new(StringComparer.Ordinal);
    private readonly HashSet<string> _startupTrustFailed = new(StringComparer.Ordinal);
    private readonly SemaphoreSlim _configGate = new(1, 1);
    private readonly CancellationTokenSource _lifetimeCancellation = new();
    private readonly Dictionary<string, CursorState> _cursors = new(StringComparer.Ordinal);
    private const int MaximumCursors = 256;
    private static readonly TimeSpan CursorLifetime = TimeSpan.FromMinutes(5);
    private readonly HashSet<Subscription> _subscriptions = [];
    private readonly EffectiveProfile _profile;
    private readonly string _productVersion;
    private readonly string _dataRoot;
    private readonly IDesktopControl? _desktop;
    private readonly bool _persistProfileState;
    private long _revision;
    private long _configRevision;
    private long _uiRevision;
    private bool _started;
    private bool _disposed;
    private int _activeOperations;
    private TaskCompletionSource<bool>? _drainCompletion;

    public ZgsTokenBarHost(
        IReadOnlyList<IZgsPlugin> plugins,
        EffectiveProfile profile,
        string productVersion,
        string dataRoot,
        IDesktopControl? desktop = null,
        bool persistProfileState = true)
    {
        _plugins = plugins
            .OrderBy(plugin => plugin.Manifest.Order)
            .ThenBy(plugin => plugin.Manifest.Id, StringComparer.Ordinal)
            .ToArray();
        _profile = profile;
        _productVersion = productVersion;
        _dataRoot = dataRoot;
        _desktop = desktop;
        _persistProfileState = persistProfileState;

        var catalogErrors = PluginValidation.ValidateCatalog(_plugins.Select(plugin => plugin.Manifest).ToArray());
        if (catalogErrors.Count > 0)
        {
            throw new InvalidOperationException($"Invalid plugin catalog: {string.Join(", ", catalogErrors)}");
        }

        _pluginsById = _plugins.ToDictionary(plugin => plugin.Manifest.Id, StringComparer.Ordinal);
        _enabled = profile.Plugins.ToDictionary(
            plugin => plugin.Id,
            plugin => plugin.Enabled,
            StringComparer.Ordinal);
        if (profile.Plugins.Count != _enabled.Count
            || profile.Plugins.Any(item =>
                !_pluginsById.TryGetValue(item.Id, out var plugin)
                || !string.Equals(item.Version, plugin.Manifest.Version, StringComparison.Ordinal))
            || _plugins.Any(plugin => !_enabled.ContainsKey(plugin.Manifest.Id))
            || _plugins.Any(plugin =>
                plugin.Manifest.Required && !_enabled[plugin.Manifest.Id])
            || _plugins.Any(plugin =>
                _enabled[plugin.Manifest.Id]
                && plugin.Manifest.Requires.Any(dependency =>
                    !_enabled.TryGetValue(dependency, out var dependencyEnabled)
                    || !dependencyEnabled)))
        {
            throw new InvalidOperationException("Profile composition is invalid.");
        }
        foreach (var plugin in _plugins)
        {
            if (!_enabled.ContainsKey(plugin.Manifest.Id))
            {
                throw new InvalidOperationException($"Profile is missing plugin {plugin.Manifest.Id}.");
            }
            _dataRevisions[plugin.Manifest.Id] = 0;
            _refreshGates[plugin.Manifest.Id] = new SemaphoreSlim(1, 1);
            _data[plugin.Manifest.Id] = EmptySnapshot(plugin.Manifest, _enabled[plugin.Manifest.Id]);
        }
    }

    public string ProfileName => _profile.Name;

    public async ValueTask StartAsync(CancellationToken cancellationToken = default)
    {
        if (!TryEnterOperation())
            throw new HostCommandException("app_disposed", "The host is shutting down.", true);
        try
        {
            await StartCoreAsync(cancellationToken);
        }
        finally
        {
            ExitOperation();
        }
    }

    private async ValueTask StartCoreAsync(CancellationToken cancellationToken)
    {
        lock (_sync)
        {
            ThrowIfDisposed();
            if (_started) return;
            _started = true;
        }

        var started = new List<IZgsPlugin>();
        try
        {
            ValidateRuntimeCatalog();
            foreach (var plugin in DependencyOrder())
            {
                if (!_enabled[plugin.Manifest.Id]) continue;
                if (plugin.Manifest.Requires.Any(dependency =>
                        !started.Any(item => item.Manifest.Id == dependency)))
                {
                    Publish(StartFailure(plugin.Manifest, PluginHealthCode.Unavailable));
                    continue;
                }
                try
                {
                    await StartPluginAsync(plugin, cancellationToken);
                    started.Add(plugin);
                }
                catch (Exception exception) when (
                    !plugin.Manifest.Required && exception is not OperationCanceledException)
                {
                    var isTrustFailure = exception is HostCommandException { Code: "trust_failed" };
                    if (isTrustFailure)
                    {
                        lock (_sync) _startupTrustFailed.Add(plugin.Manifest.Id);
                    }
                    Publish(StartFailure(
                        plugin.Manifest,
                        isTrustFailure
                            ? PluginHealthCode.TrustFailed
                            : PluginHealthCode.Unavailable));
                }
            }
            ValidateRuntimeCatalog();
            if (_persistProfileState) ProfileStateStore.SaveLastKnownGood(_dataRoot, GetProfile());
        }
        catch
        {
            foreach (var plugin in started.AsEnumerable().Reverse())
            {
                try { await plugin.StopAsync(CancellationToken.None); }
                catch { }
            }
            lock (_sync) _started = false;
            throw;
        }
    }

    public HostDescription Describe()
    {
        lock (_sync)
        {
            return new(
                ZgsHostApi.Major,
                ZgsHostApi.Minor,
                _productVersion,
                Environment.ProcessId,
                _profile.Name,
                ["plugins", "snapshots", "commands", "events", .. _desktop is null ? [] : new[] { "desktop", "mini", "mini-order", "window", "codex-accounts" }],
                RevisionsLocked());
        }
    }

    public EffectiveProfile GetProfile()
    {
        lock (_sync)
        {
            return _profile with
            {
                Plugins = _profile.Plugins
                    .Select(plugin => plugin with { Enabled = _enabled[plugin.Id] })
                    .ToArray(),
            };
        }
    }

    public IReadOnlyList<PluginStatus> ListPlugins()
    {
        lock (_sync)
        {
            return _plugins.Select(plugin =>
            {
                var id = plugin.Manifest.Id;
                return new PluginStatus(
                    plugin.Manifest,
                    _enabled[id],
                    _dataRevisions[id],
                    _data[id].Health,
                    plugin.Commands,
                    plugin.Settings);
            }).ToArray();
        }
    }

    public PluginStatus? DescribePlugin(string pluginId) =>
        ListPlugins().FirstOrDefault(status =>
            string.Equals(status.Manifest.Id, pluginId, StringComparison.Ordinal));

    public byte[]? GetPluginIconPng(string pluginId)
    {
        ProcessPluginProxy process;
        lock (_sync)
        {
            if (!_enabled.TryGetValue(pluginId, out var enabled) || !enabled
                || !_pluginsById.TryGetValue(pluginId, out var plugin)
                || plugin is not ProcessPluginProxy)
            {
                return null;
            }
            process = (ProcessPluginProxy)plugin;
        }
        return process.ReadIconPng();
    }

    public IReadOnlyDictionary<string, string> GetPluginLocalization(
        string pluginId,
        string locale)
    {
        ProcessPluginProxy process;
        lock (_sync)
        {
            if (!_enabled.TryGetValue(pluginId, out var enabled) || !enabled
                || !_pluginsById.TryGetValue(pluginId, out var plugin)
                || plugin is not ProcessPluginProxy)
            {
                return new Dictionary<string, string>(StringComparer.Ordinal);
            }
            process = (ProcessPluginProxy)plugin;
        }
        return process.ReadLocalization(locale);
    }

    public SnapshotSummary Snapshot(bool includeValues, string? pluginId = null)
    {
        lock (_sync)
        {
            if (pluginId is not null && !_pluginsById.ContainsKey(pluginId))
            {
                throw new HostCommandException("plugin_not_found", "Plugin was not found.");
            }
            IEnumerable<IZgsPlugin> selected = _plugins;
            if (pluginId is not null)
            {
                selected = selected.Where(plugin =>
                    string.Equals(plugin.Manifest.Id, pluginId, StringComparison.Ordinal));
            }
            return new(
                RevisionsLocked(),
                selected.Select(plugin =>
                {
                    var id = plugin.Manifest.Id;
                    return new PluginSnapshotSummary(
                        id,
                        _enabled[id],
                        _data[id].Health,
                        _dataRevisions[id],
                        includeValues ? _data[id].MiniCards : null);
                }).ToArray());
        }
    }

    public void Publish(PluginDataSnapshot snapshot) =>
        PublishCore(snapshot, requireEnabled: false);

    private PluginDataSnapshot PublishCore(PluginDataSnapshot snapshot, bool requireEnabled)
    {
        if (snapshot is null || string.IsNullOrWhiteSpace(snapshot.PluginId))
        {
            throw new ArgumentException("Snapshot is missing pluginId.", nameof(snapshot));
        }
        if (!_pluginsById.TryGetValue(snapshot.PluginId, out var plugin))
        {
            throw new ArgumentException("Unknown plugin.", nameof(snapshot));
        }
        var validation = PluginValidation.ValidateSnapshot(plugin.Manifest, snapshot);

        PluginDataSnapshot committed;
        List<Subscription>? backpressured = null;
        lock (_sync)
        {
            ThrowIfDisposed();
            if (!_enabled[snapshot.PluginId])
            {
                if (requireEnabled)
                    throw new HostCommandException("plugin_disabled", "Plugin is disabled.");
                return snapshot;
            }
            if (validation.Count == 0)
            {
                var existingIds = _data
                    .Where(pair => !string.Equals(pair.Key, snapshot.PluginId, StringComparison.Ordinal))
                    .SelectMany(pair => ContributionIds(pair.Value))
                    .ToHashSet(StringComparer.Ordinal);
                if (ContributionIds(snapshot).Any(id => !existingIds.Add(id)))
                {
                    validation = ["duplicate_contribution_id"];
                }
            }
            committed = validation.Count > 0
                ? snapshot with
                {
                    MiniCards = [],
                    Details = [],
                    SafeMetadata = null,
                    Health = new(
                        PluginHealthCode.InvalidContribution,
                        false,
                        false,
                        DateTimeOffset.UtcNow,
                        "plugin.invalid_contribution"),
                }
                : snapshot;
            _data[committed.PluginId] = committed;
            _dataRevisions[committed.PluginId]++;
            _revision++;
            InvalidateCursorsLocked(committed.PluginId);
            backpressured = EnqueueEventLocked(EventLocked("plugin.data.changed", committed.PluginId));
        }
        FailBackpressured(backpressured);
        return committed;
    }

    public async ValueTask<PluginDataSnapshot> RefreshPluginAsync(
        string pluginId,
        string reason,
        CancellationToken cancellationToken)
    {
        if (!TryEnterOperation())
            throw new HostCommandException("app_disposed", "The host is shutting down.", true);
        try
        {
            if (!_pluginsById.TryGetValue(pluginId, out var plugin))
            {
                throw new HostCommandException("plugin_not_found", "Plugin was not found.");
            }
            lock (_sync)
            {
                if (!_enabled[pluginId])
                {
                    throw new HostCommandException("plugin_disabled", "Plugin is disabled.");
                }
            }
            if (plugin is not IDataSource dataSource)
            {
                lock (_sync) return _data[pluginId];
            }

            var gate = _refreshGates[pluginId];
            using var operationCancellation = CancellationTokenSource.CreateLinkedTokenSource(
                cancellationToken,
                _lifetimeCancellation.Token);
            await gate.WaitAsync(operationCancellation.Token);
            try
            {
                long previousRevision;
                bool startupTrustFailed;
                lock (_sync)
                {
                    ThrowIfDisposed();
                    if (!_enabled[pluginId])
                        throw new HostCommandException("plugin_disabled", "Plugin is disabled.");
                    startupTrustFailed = _startupTrustFailed.Contains(pluginId);
                    previousRevision = _dataRevisions[pluginId];
                }
                if (startupTrustFailed)
                {
                    throw new HostCommandException("trust_failed", "Plugin failed startup trust validation.");
                }
                if (plugin is ProcessPluginProxy proxy && !proxy.IsRunning)
                {
                    await StartPluginAsync(proxy, operationCancellation.Token);
                }
                var snapshot = await dataSource.RefreshAsync(
                    new PluginRefreshContext(DateTimeOffset.UtcNow, reason, previousRevision),
                    operationCancellation.Token);
                return PublishCore(snapshot, requireEnabled: true);
            }
            catch (Exception exception) when (exception is not OperationCanceledException and not HostCommandException)
            {
                PluginDataSnapshot previous;
                lock (_sync)
                {
                    if (!_enabled[pluginId])
                        throw new HostCommandException("plugin_disabled", "Plugin is disabled.");
                    previous = _data[pluginId];
                }
                var failed = previous with
                {
                    CapturedAt = DateTimeOffset.UtcNow,
                    Health = new(
                        PluginHealthCode.Unavailable,
                        false,
                        true,
                        DateTimeOffset.UtcNow,
                        "plugin.refresh_failed"),
                };
                Publish(failed);
                return failed;
            }
            catch (HostCommandException exception)
            {
                PluginDataSnapshot previous;
                lock (_sync)
                {
                    if (!_enabled[pluginId]) throw;
                    previous = _data[pluginId];
                }
                Publish(previous with
                {
                    CapturedAt = DateTimeOffset.UtcNow,
                    Health = new(
                        exception.Code switch
                        {
                            "timeout" => PluginHealthCode.Timeout,
                            "trust_failed" => PluginHealthCode.TrustFailed,
                            _ => PluginHealthCode.Unavailable,
                        },
                        false,
                        exception.Retryable,
                        DateTimeOffset.UtcNow,
                        "plugin.refresh_failed"),
                });
                throw;
            }
            finally
            {
                gate.Release();
            }
        }
        finally
        {
            ExitOperation();
        }
    }

    public async ValueTask SetEnabledAsync(
        string pluginId,
        bool enabled,
        long expectedConfigRevision,
        CancellationToken cancellationToken)
    {
        if (!TryEnterOperation())
            throw new HostCommandException("app_disposed", "The host is shutting down.", true);
        try
        {
            using var operationCancellation = CancellationTokenSource.CreateLinkedTokenSource(
                cancellationToken,
                _lifetimeCancellation.Token);
            await _configGate.WaitAsync(operationCancellation.Token);
            try
            {
                await SetEnabledCoreAsync(
                    pluginId,
                    enabled,
                    expectedConfigRevision,
                    operationCancellation.Token);
            }
            finally
            {
                _configGate.Release();
            }
        }
        finally
        {
            ExitOperation();
        }
    }

    private async ValueTask SetEnabledCoreAsync(
        string pluginId,
        bool enabled,
        long expectedConfigRevision,
        CancellationToken cancellationToken)
    {
        if (!_pluginsById.TryGetValue(pluginId, out var plugin))
        {
            throw new HostCommandException("plugin_not_found", "Plugin was not found.");
        }
        if (!enabled && plugin.Manifest.Required)
        {
            throw new HostCommandException("plugin_required", "Required plugin cannot be disabled.");
        }

        bool changed;
        lock (_sync)
        {
            if (expectedConfigRevision != _configRevision)
            {
                throw HostCommandException.Conflict("config", _configRevision);
            }
            changed = _enabled[pluginId] != enabled;
            if (!changed) return;
            if (enabled)
            {
                var missing = plugin.Manifest.Requires
                    .FirstOrDefault(id => !_enabled.TryGetValue(id, out var dependencyEnabled) || !dependencyEnabled);
                if (missing is not null)
                {
                    throw new HostCommandException("plugin_disabled", "A required plugin dependency is disabled.");
                }
            }
            else
            {
                var dependent = _plugins.FirstOrDefault(candidate =>
                    _enabled[candidate.Manifest.Id]
                    && candidate.Manifest.Requires.Contains(pluginId, StringComparer.Ordinal));
                if (dependent is not null)
                {
                    throw new HostCommandException(
                        "plugin_required",
                        $"Disable dependent plugin {dependent.Manifest.Id} first.");
                }
            }
            // Reject queued refreshes as soon as disable starts. Enabling stays
            // invisible until its lifecycle owns the same gate as refresh.
            if (!enabled) _enabled[pluginId] = false;
        }

        var gate = _refreshGates[pluginId];
        try { await gate.WaitAsync(cancellationToken); }
        catch
        {
            lock (_sync) _enabled[pluginId] = !enabled;
            throw;
        }
        try
        {
            try
            {
                if (_started)
                {
                    if (enabled)
                    {
                        await StartPluginAsync(plugin, cancellationToken);
                    }
                    else
                    {
                        await plugin.StopAsync(cancellationToken);
                    }
                }
            }
            catch
            {
                lock (_sync)
                {
                    _enabled[pluginId] = !enabled;
                    if (enabled) _data[pluginId] = EmptySnapshot(plugin.Manifest, false);
                }
                throw;
            }

            if (_desktop is not null)
            {
                try
                {
                    await _desktop.PersistPluginEnabledAsync(pluginId, enabled, cancellationToken);
                }
                catch (OperationCanceledException) when (_lifetimeCancellation.IsCancellationRequested)
                {
                    throw;
                }
                catch
                {
                    var rolledBack = true;
                    if (_started)
                    {
                        try
                        {
                            if (enabled) await plugin.StopAsync(CancellationToken.None);
                            else await StartPluginAsync(plugin, CancellationToken.None);
                        }
                        catch
                        {
                            rolledBack = false;
                        }
                    }
                    lock (_sync)
                    {
                        _enabled[pluginId] = rolledBack ? !enabled : enabled;
                        if (enabled || !rolledBack) _data[pluginId] = EmptySnapshot(plugin.Manifest, _enabled[pluginId]);
                    }
                    throw new HostCommandException("internal", "Plugin setting could not be saved.");
                }
            }

            List<Subscription>? backpressured;
            lock (_sync)
            {
                _enabled[pluginId] = enabled;
                _startupTrustFailed.Remove(pluginId);
                _configRevision++;
                _revision++;
                _dataRevisions[pluginId]++;
                _data[pluginId] = EmptySnapshot(plugin.Manifest, enabled);
                InvalidateCursorsLocked(pluginId);
                backpressured = EnqueueEventLocked(EventLocked("plugin.config.changed", pluginId));
            }
            FailBackpressured(backpressured);
            if (_persistProfileState) ProfileStateStore.SaveLastKnownGood(_dataRoot, GetProfile());
        }
        finally
        {
            gate.Release();
        }
    }

    public PagedPluginData ReadPluginData(string pluginId, string? cursor, int pageSize)
    {
        pageSize = Math.Clamp(pageSize, 1, 32);
        lock (_sync)
        {
            var now = DateTimeOffset.UtcNow;
            PruneCursorsLocked(now);
            if (!_pluginsById.ContainsKey(pluginId))
            {
                throw new HostCommandException("plugin_not_found", "Plugin was not found.");
            }

            var dataRevision = _dataRevisions[pluginId];
            var start = 0;
            if (cursor is not null)
            {
                if (!_cursors.TryGetValue(cursor, out var state)
                    || !string.Equals(state.PluginId, pluginId, StringComparison.Ordinal)
                    || state.DataRevision != dataRevision
                    || now - state.CreatedAt > CursorLifetime)
                {
                    _cursors.Remove(cursor);
                    throw new HostCommandException("data_changed", "Plugin data changed; restart pagination.");
                }
                start = state.NextIndex;
                _cursors.Remove(cursor);
            }

            var items = FlattenData(_data[pluginId]);
            var pageItems = new List<JsonElement>(pageSize);
            var estimatedBytes = 512;
            foreach (var item in items.Skip(start).Take(pageSize))
            {
                var itemBytes = Encoding.UTF8.GetByteCount(item.GetRawText()) + 2;
                if (pageItems.Count > 0
                    && estimatedBytes + itemBytes > ZgsHostApi.MaximumFrameBytes - 1024)
                {
                    break;
                }
                if (itemBytes > ZgsHostApi.MaximumFrameBytes - 2048)
                {
                    throw new HostCommandException(
                        "invalid_request",
                        "A plugin data item exceeds the frame limit.");
                }
                pageItems.Add(item);
                estimatedBytes += itemBytes;
            }
            var page = pageItems.ToArray();
            var nextIndex = start + page.Length;
            string? nextCursor = null;
            if (nextIndex < items.Count)
            {
                TrimCursorsLocked();
                nextCursor = Convert.ToHexString(RandomNumberGenerator.GetBytes(16)).ToLowerInvariant();
                _cursors[nextCursor] = new(pluginId, dataRevision, nextIndex, now);
            }
            return new(pluginId, dataRevision, page, nextCursor);
        }
    }

    public Subscription Subscribe(bool includeValues)
    {
        lock (_sync)
        {
            if (_disposed)
                throw new HostCommandException("app_disposed", "The host is shutting down.", true);
            var subscription = new Subscription(includeValues, Snapshot(includeValues));
            _subscriptions.Add(subscription);
            return subscription;
        }
    }

    public void Unsubscribe(Subscription subscription)
    {
        lock (_sync) _subscriptions.Remove(subscription);
        subscription.Complete();
    }
}
