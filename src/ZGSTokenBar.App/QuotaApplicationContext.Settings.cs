using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>Settings: dialog lifecycle, persistence, placement and applying changes.</summary>
internal sealed partial class QuotaApplicationContext
{
    private CodexImportDialog? _codexImportDialog;
    private bool _codexImportOpening;
    private void OpenSettings()
    {
        if (_quitting) return;
        if (_settingsDialog is { IsDisposed: false } existing)
        {
            RestoreSettingsWindow(existing, Screen.FromControl(_bar).WorkingArea);
            return;
        }

        var pluginStatuses = ModuleCatalog.ListFor(_settings);
        var dialog = new SettingsForm(
            _settings,
            _bar.DeviceDpi,
            plugins: pluginStatuses,
            dockItems: _bar.DockVisibilityEntries(),
            antigravityGroups: _otherToolsModule.AntigravityGroupNames(),
            syncCockpitAccounts: () => ManageCockpitAccountsAsync(new("sync"), _shutdown.Token));
        dialog.ManageCodexImports += () => ManageCodexImports(dialog);
        _settingsDialog = dialog;
        dialog.FormClosed += SettingsDialogClosed;
        var area = Screen.FromControl(_bar).WorkingArea;
        dialog.Location = new Point(
            area.Left + Math.Max(0, (area.Width - dialog.Width) / 2),
            area.Top + Math.Max(0, (area.Height - dialog.Height) / 2));
        try
        {
            RestoreSettingsWindow(dialog, area);
        }
        catch
        {
            _settingsDialog = null;
            dialog.Dispose();
            throw;
        }
    }

    private async void ManageCodexImports(SettingsForm owner)
    {
        if (_codexImportDialog is { IsDisposed: false } existing)
        {
            existing.Activate();
            return;
        }
        bool saved;
        try
        {
            using var picker = new CodexImportDialog(new CockpitAccountImport(_store.DataDirectory), _text.IsChinese);
            _codexImportDialog = picker;
            saved = picker.ShowDialog(owner) == DialogResult.OK;
        }
        catch (Exception e) when (CodexImportDialog.IsImportError(e))
        {
            MessageBox.Show(owner, _text.IsChinese ? "无法读取已保存的导入账号。请使用原 Windows 用户重试。"
                : "Could not read saved accounts. Retry using the original Windows user.", "Codex",
                MessageBoxButtons.OK, MessageBoxIcon.Warning);
            return;
        }
        finally { _codexImportDialog = null; }
        if (saved) await RefreshAsync(forceProviderRefresh: true, codexOnly: true, importsChanged: true);
    }

    private void QueueCodexImportPicker()
    {
        if (_codexImportDialog is { Visible: true } shown) { shown.Activate(); return; }
        if (_codexImportOpening || _quitting) return;
        _codexImportOpening = true;
        _bar.BeginInvoke(() =>
        {
            _codexImportOpening = false;
            if (_quitting) return;
            OpenSettings();
            if (_settingsDialog is { IsDisposed: false } owner) ManageCodexImports(owner);
        });
    }

    /// <summary>The Settings "Save" path: persist, apply to the bar, sync plugins, refresh.</summary>
    private void ApplySavedSettings(
        AppSettings nextSettings,
        bool preserveDockRingWindowMode = false,
        IReadOnlySet<string>? editedPluginIds = null)
    {
        MergeLiveNonDialogSettings(nextSettings, _settings, preserveDockRingWindowMode, editedPluginIds);
        if (!TrySaveSettings(nextSettings, true)) return;
        var localeOnlyChange = IsLocaleOnlyChange(_settings, nextSettings);
        ApplySettingsSnapshot(nextSettings);
        if (!localeOnlyChange)
        {
            _ = RefreshAsync();
        }
    }

    internal static void MergeLiveNonDialogSettings(
        AppSettings nextSettings,
        AppSettings liveSettings,
        bool preserveDockRingWindowMode,
        IReadOnlySet<string>? editedPluginIds = null)
    {
        nextSettings.CopyPlacementStateFrom(liveSettings);
        nextSettings.CopyMiniAreaLayoutsFrom(liveSettings);
        nextSettings.GlassDockExpanded = liveSettings.GlassDockExpanded;
        nextSettings.CopyUsagePreferencesFrom(liveSettings);
        nextSettings.DockRingProviderWindowModes = AppSettings.CopyDockRingProviderWindowModes(liveSettings.DockRingProviderWindowModes);
        if (preserveDockRingWindowMode)
            nextSettings.DockRingWindowMode = DockRingWindowPolicy.NormalizeMode(liveSettings.DockRingWindowMode);
        if (editedPluginIds is not null)
        {
            var mergedIds = new HashSet<string>(liveSettings.PluginEnabled.Keys, StringComparer.Ordinal);
            foreach (var key in nextSettings.PluginEnabled.Keys) mergedIds.Add(key);
            foreach (var id in mergedIds)
            {
                if (editedPluginIds.Contains(id)) continue;
                if (liveSettings.PluginEnabled.TryGetValue(id, out var liveEnabled))
                {
                    nextSettings.SetPluginEnabled(id, liveEnabled, explicitChoice: liveSettings.HasExplicitPluginEnablement(id));
                    if (liveSettings.WasPluginAutoEnabled(id) && !liveSettings.HasExplicitPluginEnablement(id))
                        nextSettings.SetPluginAutoEnabled(id);
                }
            }
            nextSettings.Normalize();
        }
    }

    /// <summary>
    /// Perf/stability probe. First: open the real dialog and press Save without edits. Second:
    /// save a layout-changing edit (hide the first dock item), then restore the original settings.
    /// </summary>
    private void ProbeSettingsSave(bool layoutChange)
    {
        if (!layoutChange)
        {
            OpenSettings();
            if (_settingsDialog is not { IsDisposed: false } dialog) return;
            PerfTrace.Note($"probe.settings-open location={dialog.Location} size={dialog.Size} loaded={dialog.LoadedBoundsForProbe}");
            dialog.SaveForProbe();
            return;
        }
        if (!_store.TryLoad(out var original) || !_store.TryLoad(out var edited)) return;
        var first = _bar.ProbeFirstDockItemId;
        if (first is null) return;
        edited.HiddenDockItems = [.. AppSettings.CopyHiddenDockItems(edited.HiddenDockItems), first];
        PerfTrace.Note($"probe.settings-edit hide={first}");
        ApplySavedSettings(edited);
        var restore = new System.Windows.Forms.Timer { Interval = 2100 };
        restore.Tick += (_, _) =>
        {
            restore.Stop(); restore.Dispose();
            ApplySavedSettings(original);
            PerfTrace.Note("probe.settings-restored");
        };
        restore.Start();
    }

    private void SettingsDialogClosed(object? sender, FormClosedEventArgs eventArgs)
    {
        if (sender is not SettingsForm dialog) return;
        _settingsDialog = null;
        try
        {
            if (_quitting || dialog.DialogResult != DialogResult.OK || dialog.ResultSettings is null) return;
            if (!dialog.CodexTiersEdited) dialog.ResultSettings.CodexDockVisibleTiers = _settings.CodexDockVisibleTiers.ToArray();
            if (!dialog.AntigravityTiersEdited) dialog.ResultSettings.AntigravityDockVisibleTiers = _settings.AntigravityDockVisibleTiers.ToArray();
            ApplySavedSettings(
                dialog.ResultSettings,
                preserveDockRingWindowMode: !dialog.DockRingWindowModeEdited,
                editedPluginIds: dialog.EditedPluginIds());
        }
        finally
        {
            dialog.Dispose();
        }
    }

    private void SavePlacement(WindowPlacementCommit commit)
    {
        if (_quitting) return;
        var previous = new AppSettings();
        previous.CopyPlacementStateFrom(_settings);
        _settings.PlacementSchemaVersion = AppSettings.CurrentPlacementSchemaVersion;
        _settings.PlacementProfiles.Remove(commit.TopologyKey);
        _settings.PlacementProfiles[commit.TopologyKey] = commit.Profile.Copy();
        _settings.TrimPlacementProfiles(commit.TopologyKey);
        _settings.TaskbarDocked = commit.Profile.IsDocked;
        if (commit.DockedMonitorName is not null && commit.DockedPosition is { } position)
        {
            _settings.TaskbarMonitor = commit.DockedMonitorName;
            _settings.TaskbarPosition = Math.Clamp(position, 0, 1);
            _settings.TaskbarPositions = new Dictionary<string, double>(
                commit.LegacyTaskbarPositions,
                StringComparer.OrdinalIgnoreCase);
        }
        if (commit.FloatingLocation is { } floating)
        {
            _settings.WindowX = floating.X;
            _settings.WindowY = floating.Y;
        }
        if (!TrySaveSettings(_settings))
        {
            _settings.CopyPlacementStateFrom(previous);
        }
    }

    private void ApplySettingsSnapshot(AppSettings settings)
    {
        _settings = settings;
        _text = NativeText.For(_settings.Locale);
        if (_allowGlobalStartupRegistration)
        {
            StartupManager.Apply(_settings.OpenAtLogin);
        }
        ApplyRefreshInterval();
        _bar.ApplySettings(_settings);
        _otherToolsModule.SetAntigravityPrimaryGroup(_settings.AntigravityPrimaryGroup);
        _otherToolsModule.ApplyPreferences(_settings.UsageBoardLightTheme, _settings.UsageBoardCollapsedLedgers);
        _routerModule?.ApplyHistoryScopePreference(_settings.RouterHistoryScope);
        _ = UpdateProviderActivityAsync(requestRefresh: false);
        _bar.SetQuotaPaceEstimates(QuotaPaceEstimates(_snapshot, DateTimeOffset.UtcNow));
        ApplyClockInterval();
        ApplyText();
        ApplyGenericPluginCards();
    }

    private void SavePreference<T>(
        T next,
        Func<T> getCurrent,
        Action<T> setCurrent,
        Func<T, T, bool> equals,
        Action? onRollback = null)
    {
        if (_quitting) return;
        var previous = getCurrent();
        if (equals(previous, next)) return;
        setCurrent(next);
        if (!TrySaveSettings(_settings))
        {
            setCurrent(previous);
            onRollback?.Invoke();
        }
    }

    private void SaveGlassExpanded(bool expanded) =>
        SavePreference(expanded, () => _settings.GlassDockExpanded, v => _settings.GlassDockExpanded = v, (a, b) => a == b);

    private void SaveUsageProviderOrder(string[] order) =>
        SavePreference(
            AppSettings.CopyUsageProviderOrder(order),
            () => AppSettings.CopyUsageProviderOrder(_settings.UsageProviderOrder),
            v => _settings.UsageProviderOrder = v,
            (a, b) => a.SequenceEqual(b, StringComparer.Ordinal),
            () => _bar.ApplySettings(_settings));

    private void SaveUsageBreakdownPeriod(TokenBreakdownPeriod period) =>
        SavePreference(
            UsagePopoverPreferences.ToName(period),
            () => _settings.UsageBreakdownPeriod,
            v => _settings.UsageBreakdownPeriod = v,
            StringComparer.Ordinal.Equals,
            () => _bar.ApplySettings(_settings));

    private void SaveUsageActivityGrain(TokenActivityGrain grain) =>
        SavePreference(
            UsagePopoverPreferences.ToName(grain),
            () => _settings.UsageActivityGrain,
            v => _settings.UsageActivityGrain = v,
            StringComparer.Ordinal.Equals,
            () => _bar.ApplySettings(_settings));

    private void SaveUsageSelectedProvider(string? providerId) =>
        SavePreference(
            UsagePopoverPreferences.NormalizeSelectedProvider(providerId),
            () => _settings.UsageSelectedProvider,
            v => _settings.UsageSelectedProvider = v,
            StringComparer.Ordinal.Equals,
            () => _bar.ApplySettings(_settings));

    private void SaveUsageBoardLightTheme(bool light) =>
        SavePreference(
            light,
            () => _settings.UsageBoardLightTheme,
            v => _settings.UsageBoardLightTheme = v,
            (a, b) => a == b,
            () => _otherToolsModule.ApplyPreferences(_settings.UsageBoardLightTheme, _settings.UsageBoardCollapsedLedgers));

    private void SaveUsageBoardCollapsedLedgers(string[] ledgers) =>
        SavePreference(
            UsagePopoverPreferences.CopyCollapsedLedgers(ledgers),
            () => UsagePopoverPreferences.CopyCollapsedLedgers(_settings.UsageBoardCollapsedLedgers),
            v => _settings.UsageBoardCollapsedLedgers = v,
            (a, b) => a.SequenceEqual(b, StringComparer.Ordinal),
            () => _otherToolsModule.ApplyPreferences(_settings.UsageBoardLightTheme, _settings.UsageBoardCollapsedLedgers));

    private void SaveRouterHistoryScope(string scope) =>
        SavePreference(
            UsagePopoverPreferences.NormalizeRouterHistoryScope(scope),
            () => _settings.RouterHistoryScope,
            v => _settings.RouterHistoryScope = v,
            StringComparer.Ordinal.Equals,
            () => _routerModule.ApplyHistoryScopePreference(_settings.RouterHistoryScope));

    private void SaveDockRingWindowMode(string? providerId, string? mode)
    {
        if (_quitting) return;
        var previousGlobal = _settings.DockRingWindowMode;
        var previousOverrides = AppSettings.CopyDockRingProviderWindowModes(_settings.DockRingProviderWindowModes);
        if (providerId is null)
        {
            _settings.DockRingWindowMode = DockRingWindowPolicy.NormalizeMode(mode);
        }
        else if (string.Equals(providerId, "*", StringComparison.Ordinal) && mode is null)
        {
            _settings.DockRingProviderWindowModes.Clear();
        }
        else
        {
            var key = DockRingWindowPolicy.NormalizeProviderId(providerId);
            if (key.Length == 0) return;
            if (mode is null) _settings.DockRingProviderWindowModes.Remove(key);
            else _settings.DockRingProviderWindowModes[key] = DockRingWindowPolicy.NormalizeMode(mode);
        }

        if (!TrySaveSettings(_settings))
        {
            _settings.DockRingWindowMode = previousGlobal;
            _settings.DockRingProviderWindowModes = previousOverrides;
            _bar.ApplySettings(_settings);
            return;
        }
        _bar.SetQuotaPaceEstimates(QuotaPaceEstimates(_snapshot, DateTimeOffset.UtcNow));
    }

    private bool TrySaveSettings(AppSettings settings, bool showError = false)
    {
        try
        {
            _store.Save(settings);
            return true;
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            if (showError && !_bar.IsDisposed)
            {
                MessageBox.Show(
                    _bar,
                    _text.SettingsSaveFailed,
                    _text.SettingsNotSaved,
                    MessageBoxButtons.OK,
                    MessageBoxIcon.Warning);
            }
            return false;
        }
    }

    private void ApplyText()
    {
        _refreshMenuItem.Text = _text.RefreshNow;
        _codexStrategyMenuItem.Text = CodexStrategyPopoverForm.TitleFor(_text);
        if (_availableUpdate is { } update) _updateMenuItem.Text = _text.UpdateTo(update.Version);
        _settingsMenuItem.Text = _text.Settings;
        _quitMenuItem.Text = _text.Quit;
        _tray.Text = _text.TrayText;
    }

    internal static void RestoreSettingsWindow(Form dialog, Rectangle? fallbackWorkingArea = null) =>
        SettingsWindowPlacement.Restore(dialog, fallbackWorkingArea);

    internal static Point RestoredSettingsLocation(
        Rectangle bounds,
        IReadOnlyList<Rectangle> workingAreas,
        Rectangle fallbackWorkingArea) =>
        SettingsWindowPlacement.RestoredLocation(bounds, workingAreas, fallbackWorkingArea);

    internal static bool IsLocaleOnlyChange(AppSettings previous, AppSettings next) =>
        SettingsChangeDetector.IsLocaleOnlyChange(previous, next);
}
