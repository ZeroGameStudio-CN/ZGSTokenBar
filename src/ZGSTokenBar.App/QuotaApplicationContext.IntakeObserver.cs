using ZGSTokenBar.Core;
using ZGSTokenBar.Host;
using ZGSTokenBar.Plugin.Intake;

namespace ZGSTokenBar.App;

internal sealed partial class QuotaApplicationContext
{
    private static readonly TimeSpan IntakeSummaryInterval = TimeSpan.FromSeconds(30);
    private IntakeObserverClient? _intakeSummaryClient;
    private CancellationTokenSource? _intakeSummaryRead;
    private bool? _intakeSummaryHealthy;
    private long _intakeSummaryObservedAt;
    private IntakeGatewaySummary? _intakeLastSummary;
    private IntakeGatewayOverview? _intakeOverview;
    private MonitorPanelForm? ActiveIntakePanel => _intakeObserver is { Visible: true, IsDisposed: false } ? _intakeObserver : null;
    private bool IntakeEnabled => _settings.IsPluginEnabled(MiniAreaIds.Intake, IntakeObserverPlugin.DefaultEnabled)
        && _pluginHost.DescribePlugin(MiniAreaIds.Intake) is { Enabled: true };

    private void ShowIntakeObserver()
    {
        if (_quitting) return;
        if (!IntakeEnabled) throw new HostCommandException("plugin_disabled", "Work intake module is disabled.");
        _bar.OpenPluginPopover(MiniAreaIds.Intake, pinned: true);
    }

    private void IntakePopoverRequested(object? sender, PluginPopoverRequest request)
    {
        if (request.PluginId != MiniAreaIds.Intake || !IntakeEnabled || _quitting) return;
        var panel = EnsureIntakeObserver();
        panel.ShowFor(_bar, request.Anchor, request.Pinned, request.Scale, request.Theme, request.Animate, request.Immediate);
        request.Popup = panel;
    }

    private MonitorPanelForm EnsureIntakeObserver()
    {
        if (_intakeObserver is null || _intakeObserver.IsDisposed)
        {
            _intakeObserver = new(_text.IsChinese, readGlobalOverview: ReadGlobalOverviewAsync);
            _intakeObserver.PinChanged += (_, pinned) => _bar.PinPluginPopover(pinned);
            _intakeObserver.CloseRequested += (_, _) => _bar.HidePluginPopover(MiniAreaIds.Intake);
        }
        return _intakeObserver;
    }

    private void RegisterIntakeSummary() => _refreshScheduler.Add("intake-summary", () => IntakeSummaryInterval,
        async () => { await RefreshIntakeSummaryAsync(); return true; }, firstDelay: TimeSpan.FromSeconds(3));

    private async Task RefreshIntakeSummaryAsync()
    {
        if (_quitting || _bar.IsDisposed || _intakeSummaryRead is not null) return;
        if (!IntakeEnabled)
        {
            ResetIntakeSummary();
            return;
        }
        _bar.SetIntakeServiceConfigured(true);
        using var operation = CancellationTokenSource.CreateLinkedTokenSource(_shutdown.Token);
        _intakeSummaryRead = operation;
        var previous = _intakeLastSummary;
        try
        {
            try { await ReadGlobalOverviewAsync(null, operation.Token); }
            catch (IntakeReadException error) when (error.Code == "not_found")
            {
                var summary = await _intakeSummaryClient!.LegacySummaryAsync(operation.Token);
                if (!operation.IsCancellationRequested && !_quitting && IntakeEnabled && ReferenceEquals(previous, _intakeLastSummary))
                {
                    _intakeOverview = null;
                    _intakeLastSummary = summary;
                    PublishIntakeCount(summary.ProcessingCount);
                }
            }
        }
        catch (OperationCanceledException) when (operation.IsCancellationRequested) { }
        catch (IntakeReadException error)
        {
            AppDiagnostics.RecordMonitorFailure("intake", "gateway-summary", "zgs-ops", error.Code);
            if (!operation.IsCancellationRequested && !_quitting && IntakeEnabled && ReferenceEquals(previous, _intakeLastSummary))
                PublishIntakeCount(null);
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException or InvalidOperationException)
        {
            AppDiagnostics.RecordMonitorFailure("intake", "gateway-summary", "zgs-ops", AppDiagnostics.MonitorFailureCode(error));
            if (!operation.IsCancellationRequested && !_quitting && IntakeEnabled && ReferenceEquals(previous, _intakeLastSummary))
                PublishIntakeCount(null);
        }
        finally { _intakeSummaryRead = null; }
    }

    private async Task<IntakeGatewayOverview> ReadGlobalOverviewAsync(IntakeAccess? access, CancellationToken token)
    {
        if (access is not null && _intakeSummaryHealthy == true && _intakeOverview is { } cached && cached.Revision == access.Revision
            && (DateTimeOffset.UtcNow - cached.Summary.ObservedAt).TotalSeconds is >= 0 and < 10) return cached;
        var client = _intakeSummaryClient ??= new IntakeObserverClient();
        var overview = await client.OverviewAsync(null, token);
        token.ThrowIfCancellationRequested();
        if (access is not null && overview.Revision != access.Revision) throw new IntakeReadException("account_changed");
        if (!_quitting && IntakeEnabled && (_intakeOverview is null || overview.Summary.ObservedAt >= _intakeOverview.Summary.ObservedAt))
        {
            _intakeOverview = overview;
            _intakeLastSummary = overview.Summary;
            PublishIntakeCount(overview.Summary.ProcessingCount);
        }
        return overview;
    }

    private void PublishIntakeCount(int? count)
    {
        if (_quitting || _bar.IsDisposed) return;
        _intakeSummaryHealthy = count.HasValue;
        _intakeSummaryObservedAt = Environment.TickCount64;
        _bar.SetIntakeProcessingCount(count);
    }

    private void ResetIntakeSummary()
    {
        if (_intakeSummaryRead is { } reading) _ = reading.CancelAsync();
        _intakeSummaryHealthy = null;
        _intakeOverview = null;
        _intakeLastSummary = null;
        _bar.SetIntakeProcessingCount(null);
    }

    private void CloseIntakeObservers()
    {
        ResetIntakeSummary();
        _bar.SetIntakeServiceConfigured(false);
        _intakeObserver?.Close();
    }
}
