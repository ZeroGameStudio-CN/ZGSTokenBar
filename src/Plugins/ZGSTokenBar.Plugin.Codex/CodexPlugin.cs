using ZGSTokenBar.Core;
using ZGSTokenBar.PluginAdapters;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Plugin.Codex;

public sealed class CodexPlugin : BuiltinPluginBase, IDataSource, ILocalCredentialProbe
{
    private readonly HttpClient _httpClient = new() { Timeout = TimeSpan.FromSeconds(15) };
    private string? _dataDirectory;

    public override PluginManifest Manifest => new(
        1, "zgstokenbar.provider.codex", "1.0.0", 1, 0, PluginRuntime.Builtin,
        false, "codex", ["quota", "health", "accounts", "settings", "commands", "local-credentials"],
        false, 110, [])
    {
        DisplayName = "Codex",
    };

    public override ValueTask StartAsync(PluginStartContext context, CancellationToken cancellationToken)
    {
        _dataDirectory = context.HostDataRoot ?? context.DataRoot;
        return base.StartAsync(context, cancellationToken);
    }

    public async ValueTask<PluginDataSnapshot> RefreshAsync(
        PluginRefreshContext context,
        CancellationToken cancellationToken)
    {
        var result = await CodexQuotaService.ForDataDirectory(_httpClient, _dataDirectory).FetchAsync(cancellationToken);
        return CorePluginProjection.Provider(
            Manifest.Id,
            "codex",
            "provider.codex.icon",
            "accent.codex",
            result);
    }

    public ValueTask<bool> HasLocalCredentialsAsync(CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        return ValueTask.FromResult(CodexQuotaService.HasLocalCredentials());
    }

    public override ValueTask DisposeAsync()
    {
        _httpClient.Dispose();
        return ValueTask.CompletedTask;
    }
}
