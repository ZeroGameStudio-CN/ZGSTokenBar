using System.Reflection;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>Built-in module cards (Router, DeepSeek Harness, Usage Providers) and module enablement control.</summary>
internal sealed partial class QuotaApplicationContext
{
    private async Task RefreshDeepSeekHarnessAsync()
    {
        if (!_settings.IsPluginEnabled(ModuleCatalog.DeepSeekHarnessId, false))
        {
            if (Interlocked.Exchange(ref _deepSeekCard, null) is not null && !_bar.IsDisposed)
                ApplyGenericPluginCards();
            return;
        }
        try
        {
            var result = await Task.Run(() => _deepSeekClient.FetchAsync(_shutdown.Token).AsTask(), _shutdown.Token);
            if (_shutdown.IsCancellationRequested || _bar.IsDisposed) return;
            if (result.Snapshot is not { } snapshot)
            {
                if (Interlocked.Exchange(ref _deepSeekCard, null) is not null) ApplyGenericPluginCards();
                return;
            }
            var valueStatus = result.IsCached
                ? "cached"
                : snapshot.IsAvailable ? "available" : "unavailable";
            var card = new MiniCardContribution(
                "ai-gateway-balance",
                ModuleCatalog.DeepSeekHarnessId,
                "services",
                ContributionKind.Balance,
                400,
                "DeepSeek Harness",
                "deepseek.icon",
                "teal",
                [
                    new ContributionSummaryItem(
                        "deepseek.balance.total",
                        new ContributionValue("currency", Text: snapshot.Currency, Decimal: snapshot.TotalBalance),
                        valueStatus),
                ]);
            Volatile.Write(ref _deepSeekCard, card);
            ApplyGenericPluginCards();
        }
        catch (OperationCanceledException) when (_shutdown.IsCancellationRequested) { }
        catch { }
    }

    private void ApplyGenericPluginCards()
    {
        if (_bar.IsDisposed) return;
        var zh = _settings.Locale == "zh-CN";
        var cards = new List<PluginMiniCardView>();
        if (_routerModule?.CurrentCard is { } routerCard)
        {
            var labels = new Dictionary<string, string>(StringComparer.Ordinal)
            {
                ["Router"] = "Router",
                ["router.state"] = zh ? "状态" : "State",
                ["router.task"] = zh ? "任务" : "Task",
                ["router.queued"] = zh ? "排队（全部项目）" : "Queued (all projects)",
                ["router.project"] = zh ? "项目" : "Project",
                ["router.phase"] = zh ? "阶段" : "Phase",
                ["router.elapsed"] = zh ? "已运行" : "Elapsed",
            };
            cards.Add(new PluginMiniCardView(RouterPlugin.Id, "Router", routerCard, labels, null));
        }
        if (_settings.IsPluginEnabled(ModuleCatalog.DeepSeekHarnessId, false)
            && Volatile.Read(ref _deepSeekCard) is { } deepSeekCard)
        {
            var labels = new Dictionary<string, string>(StringComparer.Ordinal)
            {
                ["DeepSeek Harness"] = "DeepSeek Harness",
                ["deepseek.balance.total"] = zh ? "余额" : "Balance",
            };
            cards.Add(new PluginMiniCardView(
                ModuleCatalog.DeepSeekHarnessId,
                "DeepSeek Harness",
                deepSeekCard,
                labels,
                LoadDeepSeekIconBytes()));
        }
        cards.AddRange(_otherToolsModule.Cards(zh, id => _settings.IsPluginEnabled(id, true)));
        _bar.SetPluginMiniCards(cards);
    }

    private byte[]? LoadDeepSeekIconBytes()
    {
        if (_deepSeekIconBytes is not null) return _deepSeekIconBytes;
        using var stream = Assembly.GetExecutingAssembly()
            .GetManifestResourceStream("ZGSTokenBar.App.Assets.deepseek-whale-icon.png");
        if (stream is null) return null;
        using var memory = new MemoryStream();
        stream.CopyTo(memory);
        return _deepSeekIconBytes = memory.ToArray();
    }

    public ValueTask<IReadOnlyList<ModuleStatus>> ListModulesAsync(CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync<IReadOnlyList<ModuleStatus>>(
            () => ModuleCatalog.ListFor(_settings),
            cancellationToken));

    public ValueTask<ModuleStatus> SetModuleEnabledAsync(
        string moduleId,
        bool enabled,
        CancellationToken cancellationToken) =>
        new(InvokeOnUiAsync(
            () =>
            {
                if (!ModuleCatalog.TryFind(moduleId, out var entry))
                    throw new HostCommandException("plugin_not_found", "Module was not found.");
                if (!enabled && entry.Required)
                    throw new HostCommandException("plugin_required", "Required module cannot be disabled.");
                var previous = _settings.IsPluginEnabled(moduleId, entry.DefaultEnabled);
                _settings.SetPluginEnabled(moduleId, enabled);
                if (!TrySaveSettings(_settings))
                {
                    _settings.SetPluginEnabled(moduleId, previous);
                    throw new IOException("Module setting could not be saved.");
                }
                _activeProviders = ActiveProviders(_settings);
                _bar.ApplySettings(_settings);
                _bar.SetActiveProviders(_activeProviders);
                ApplyGenericPluginCards();
                _ = RefreshAsync(userInitiated: true);
                return new ModuleStatus(
                    entry.Id,
                    entry.DisplayName,
                    ModuleCatalog.IsEnabled(_settings, entry.Id, entry.DefaultEnabled),
                    entry.DefaultEnabled,
                    entry.Required);
            },
            cancellationToken));
}
