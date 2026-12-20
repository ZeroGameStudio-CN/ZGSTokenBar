using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

internal sealed class RouterModule : IDisposable
{
    private readonly BarForm _bar;
    private readonly RouterPlugin _observer;
    private readonly Action _onCardChanged;
    private readonly Func<bool> _enabled;
    private readonly CancellationToken _shutdown;
    internal const string RefreshSource = "router-monitor";
    internal static readonly TimeSpan RefreshInterval = TimeSpan.FromSeconds(2);
    /// <summary>A failing monitor read backs off 2 → 4 → 8 → 16 s and returns to 2 s on success.</summary>
    internal static readonly TimeSpan MaxRefreshBackoff = TimeSpan.FromSeconds(16);
    private readonly RefreshScheduler _scheduler;
    private RouterMonitorForm? _window;
    private string _historyScopePreference = UsagePopoverPreferences.DefaultRouterHistoryScope;
    private bool _disposed;
    private MiniCardContribution? _currentCard;
    public event EventHandler<string>? HistoryScopeChanged;
    internal string HistoryScopePreference => _historyScopePreference;
    internal MiniCardContribution? CurrentCard => _enabled() ? Volatile.Read(ref _currentCard) : null;
    public bool Visible => _window is { Visible: true, IsDisposed: false };
    internal string? TimingSummary => Visible ? _window!.TimingSummary : null;
    internal string? SelectedSlot => Visible ? _window!.SelectedSlot : null;
    internal bool DetailsVisible => Visible && _window!.DetailsVisible;
    internal string? Page => !Visible ? null : _window!.HistoryFocused ? "history" : "overview";
    internal string? WorkspaceStatus => Visible ? _window!.WorkspaceStatus : null;
    internal int? VerifyQueueCount => Visible ? _window!.VerifyQueueCount : null;
    internal int? RecentCount => Visible ? _window!.RecentCount : null;
    internal UiBounds? PanelBounds => Visible && _window is { } panel
        ? new UiBounds(panel.Left, panel.Top, panel.Width, panel.Height) : null;
    public RouterSnapshot? Snapshot => _window is { IsDisposed: false } ? _window.Snapshot : null;
    internal (bool? Healthy, long Version) MonitorHealth => _enabled() ? _monitorHealth : default;
    private (bool? Healthy, long Version) _monitorHealth;

    public RouterModule(BarForm bar, Action onCardChanged, Func<bool> enabled, CancellationToken shutdown, RefreshScheduler scheduler, RouterPlugin? observer = null)
    {
        (_bar, _onCardChanged, _enabled, _shutdown, _scheduler, _observer) = (bar, onCardChanged, enabled, shutdown, scheduler, observer ?? new RouterPlugin());
        _bar.PluginPopoverRequested += Requested;
        _scheduler.Add(RefreshSource, () => RefreshInterval, RefreshMonitorAsync, maxBackoff: MaxRefreshBackoff);
        // Use the first free message-loop turn instead of racing the user's first click.
        Application.Idle += WarmOnIdle;
    }

    private void WarmOnIdle(object? sender, EventArgs args)
    {
        Application.Idle -= WarmOnIdle;
        if (_disposed || _shutdown.IsCancellationRequested || !_enabled() || _bar.IsDisposed) return;
        var window = EnsureWindow();
        if (window.Visible) return;
        window.Prewarm(_bar.UiScale, _bar.UiTheme, Screen.FromRectangle(_bar.ScreenBounds).WorkingArea);
        _ = window.WarmInBackgroundAsync();
    }

    /// <summary>One monitor read; false (back off) when the Router host rejects or fails it.</summary>
    private async Task<bool> RefreshMonitorAsync()
    {
        if (_disposed || _shutdown.IsCancellationRequested) return true;
        if (!_enabled())
        {
            _monitorHealth = default;
            if (Interlocked.Exchange(ref _currentCard, null) is not null) NotifyCardChanged();
            _bar.HidePluginPopover(RouterPlugin.Id);
            _window?.Close();
            return true;
        }
        try
        {
            var reading = await _observer.RefreshAsync(_shutdown);
            _monitorHealth = (reading.Connected, Environment.TickCount64);
            Volatile.Write(ref _currentCard, reading.Card);
            NotifyCardChanged();
            if (reading.Connected && _window is { IsDisposed: false, Visible: false } && !_bar.IsDisposed && _bar.IsHandleCreated)
            {
                try { _bar.BeginInvoke(() => { if (_window is { IsDisposed: false, Visible: false } window) _ = window.WarmInBackgroundAsync(); }); }
                catch (InvalidOperationException) { }
            }
            return reading.Connected;
        }
        catch (OperationCanceledException) { return true; }
        catch (Exception e) when (e is HostCommandException or InvalidOperationException)
        {
            _monitorHealth = (false, Environment.TickCount64);
            return false;
        }
    }

    private void NotifyCardChanged()
    {
        if (_disposed || _bar.IsDisposed) return;
        try
        {
            if (_bar.InvokeRequired) _bar.BeginInvoke(_onCardChanged);
            else _onCardChanged();
        }
        catch (InvalidOperationException) { }
    }

    private void Requested(object? sender, PluginPopoverRequest request)
    {
        if (request.PluginId != RouterPlugin.Id || !_enabled()) return;
        var clicked = System.Diagnostics.Stopwatch.GetTimestamp();
        var window = EnsureWindow();
        if (!request.Pinned && !window.Visible) window.PrepareOverview();
        if (request.Pinned && !window.Visible) window.MarkOpenRequested(clicked);
        using (PerfTrace.Measure("router.panel.show"))
            window.ShowFor(_bar, request.Anchor, request.Pinned, request.Scale, request.Theme, request.Animate, request.Immediate);
        request.Popup = window;
    }

    public void ApplyHistoryScopePreference(string? scopeName)
    {
        var normalized = UsagePopoverPreferences.NormalizeRouterHistoryScope(scopeName);
        _historyScopePreference = normalized;
        if (_window is { IsDisposed: false } window) window.SetHistoryScopePreference(normalized);
    }

    private RouterMonitorForm EnsureWindow()
    {
        if (_window is { IsDisposed: false } existing) return existing;
        using var create = PerfTrace.Measure("router.panel.create");
        _window = new RouterMonitorForm();
        _window.SetHistoryScopePreference(_historyScopePreference);
        _window.HistoryScopeChanged += (_, scope) =>
        {
            var normalized = UsagePopoverPreferences.NormalizeRouterHistoryScope(scope);
            if (string.Equals(_historyScopePreference, normalized, StringComparison.Ordinal)) return;
            _historyScopePreference = normalized;
            HistoryScopeChanged?.Invoke(this, normalized);
        };
        _window.PinChanged += (_, pinned) => _bar.PinPluginPopover(pinned);
        _window.CloseRequested += (_, _) => _bar.HidePluginPopover();
        return _window;
    }

    public async Task SetVisibleAsync(bool visible, bool history, string? projectKey, bool details)
    {
        if (!visible) { _bar.HidePluginPopover(RouterPlugin.Id); return; }
        if (!_enabled()) throw new HostCommandException("plugin_disabled", "Router module is disabled.");
        var window = EnsureWindow();
        if (!history && !window.Visible) window.PrepareOverview();
        if ((!window.Visible || !window.Pinned) && !_bar.OpenPluginPopover(RouterPlugin.Id, pinned: true))
            throw new HostCommandException("router_unavailable", "The Router panel could not be opened.");
        if (projectKey is not null)
        {
            await window.SelectProjectAsync(projectKey);
            if (window.Snapshot?.ProjectKey != projectKey)
                throw new HostCommandException("router_project_unavailable", "Project is unavailable. Refresh router projects.");
        }
        else if (details) await window.SetDetailsAsync(true);
        else if (history) await window.OpenAllHistoryAsync();
        else await window.ShowOverviewAsync();
    }

    public void Dispose()
    {
        _bar.PluginPopoverRequested -= Requested;
        _disposed = true;
        _scheduler.Remove(RefreshSource);
        Application.Idle -= WarmOnIdle;
        _window?.Dispose();
        _observer.Dispose();
        // The monitor and all Editor jobs have their own lifetime and ownership.
    }
}
