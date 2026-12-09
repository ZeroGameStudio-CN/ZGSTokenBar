using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Host;

public interface IDesktopControl
{
    ValueTask PersistPluginEnabledAsync(
        string pluginId,
        bool enabled,
        CancellationToken cancellationToken);
    ValueTask<MiniState> GetMiniStateAsync(CancellationToken cancellationToken);
    ValueTask<MiniMutationResult> SetMiniCollapsedAsync(
        bool collapsed,
        long expectedUiRevision,
        CancellationToken cancellationToken);
    ValueTask<MiniMutationResult> SetMiniAreaAsync(
        string areaId,
        bool? collapsed,
        int? width,
        long expectedUiRevision,
        CancellationToken cancellationToken);
    ValueTask<MiniMutationResult> MoveMiniAreaAsync(
        string areaId,
        string? beforeAreaId,
        long expectedUiRevision,
        CancellationToken cancellationToken);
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
    ValueTask SetRouterVisibleAsync(bool visible, CancellationToken cancellationToken) =>
        ValueTask.FromException(new HostCommandException("command_requires_desktop", "Router view requires the native desktop."));
    ValueTask SetIntakeVisibleAsync(bool visible, CancellationToken cancellationToken) =>
        ValueTask.FromException(new HostCommandException("command_requires_desktop", "Work intake view requires the native desktop."));
    ValueTask RequestExitAsync(CancellationToken cancellationToken);
}
