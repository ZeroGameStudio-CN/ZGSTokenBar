using ZGSTokenBar.Host;
using ZGSTokenBar.Plugin.AiGatewayObserver;
using ZGSTokenBar.PluginSdk;

internal partial class Program
{
#if PACKAGE_PROTOCOL_ONLY
    static int Main(string[] args) => RunPluginPackage(args);
#endif

    static int RunPluginPackage(string[] args)
    {
        if (args.Length != 3 || !string.Equals(args[0], "--ai-gateway-plugin-package", StringComparison.OrdinalIgnoreCase))
            return 2;
        TestAiGatewayPluginPackage(args[1], args[2]);
        Console.WriteLine("PASS AI Gateway verified package host protocol");
        return 0;
    }

    static void TestAiGatewayPluginPackage(string packagePath, string sha256)
    {
        var dataRoot = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-deepseek-harness-package-{Guid.NewGuid():N}");
        var harnessHome = Path.Combine(dataRoot, "empty-harness");
        var originalDshHome = Environment.GetEnvironmentVariable("DSH_HOME");
        Directory.CreateDirectory(dataRoot);
        Directory.CreateDirectory(harnessHome);
        try
        {
            using (var archive = System.IO.Compression.ZipFile.OpenRead(packagePath))
            {
                Equal(
                    false,
                    archive.Entries.Any(entry => string.Equals(
                        entry.FullName,
                        "observer-endpoint.v1.json",
                        StringComparison.OrdinalIgnoreCase)),
                    "DeepSeek Harness package contains no private observer endpoint asset");
            }

            Environment.SetEnvironmentVariable("DSH_HOME", harnessHome);
            var manager = new PluginPackageManager(dataRoot);
            var installed = manager.EnsureInstalled(packagePath, sha256);
            Equal(PluginIdentity.Id, installed.PluginId, "package installs under the stable plugin ID");
            Equal(
                installed.Path,
                manager.EnsureInstalled(packagePath, sha256).Path,
                "verified bundled installation is idempotent for the same plugin version");
            var credentialBroker = new RecordingPluginCredentialBroker();
            var proxy = manager.LoadProcessPlugins(credentialBroker).OfType<ProcessPluginProxy>().Single();
            try
            {
                Equal("1.2.5", proxy.Manifest.Version, "package advertises the shared frame protocol implementation");
                Equal("DeepSeek Harness", proxy.Manifest.DisplayName, "package advertises the Harness provider name");
                Equal(2, proxy.Manifest.Capabilities.Count, "package declares balance and local-discovery capabilities");
                Equal(true, proxy.Manifest.Capabilities.Contains("balance"), "package declares generic balance data");
                Equal(true, proxy.Manifest.Capabilities.Contains("local-credentials"), "package declares its local-only discovery probe");
                Equal(0, proxy.Manifest.CredentialSlots.Count, "package declares no host credential slots");
                Equal(
                    false,
                    Directory.EnumerateFiles(installed.Path, "*", SearchOption.AllDirectories)
                        .Any(path => string.Equals(
                            Path.GetFileName(path),
                            "observer-endpoint.v1.json",
                            StringComparison.OrdinalIgnoreCase)),
                    "installed plugin contains no private observer endpoint asset");
                proxy.StartAsync(
                        new PluginStartContext(
                            "acceptance",
                            Path.Combine(dataRoot, "plugin-data"),
                            DateTimeOffset.UtcNow),
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                Equal(true, proxy.ProcessId is not null, "native plugin completes the verified process handshake");
                Equal(0, proxy.Settings.Count, "native plugin exposes no host settings through the protocol");
                Equal(
                    false,
                    proxy.HasLocalCredentialsAsync(CancellationToken.None).AsTask().GetAwaiter().GetResult(),
                    "verified process probe reports no credentials in an isolated Harness home");
                Equal(
                    "DeepSeek Harness",
                    proxy.ReadLocalization("en")["zgstokenbar.provider.ai-gateway.title"],
                    "package localization is integrity-checked and readable");
                var snapshot = proxy.RefreshAsync(
                        new PluginRefreshContext(DateTimeOffset.UtcNow, "acceptance", 0),
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                Equal(PluginHealthCode.MissingCredentials, snapshot.Health.Code, "an isolated empty Harness home reports missing provider credentials");
                Equal(0, snapshot.MiniCards.Count, "package acceptance does not contact DeepSeek without Harness credentials");
                Equal(0, credentialBroker.ResolveCalls, "DeepSeek Harness never calls the host credential broker");
            }
            finally
            {
                proxy.DisposeAsync().AsTask().GetAwaiter().GetResult();
            }
        }
        finally
        {
            Environment.SetEnvironmentVariable("DSH_HOME", originalDshHome);
            if (Directory.Exists(dataRoot)) Directory.Delete(dataRoot, recursive: true);
        }
    }
}

sealed class RecordingPluginCredentialBroker : IPluginCredentialBroker
{
    public int ResolveCalls { get; private set; }

    public ValueTask<string?> ResolveAsync(
        string pluginId,
        string slot,
        CancellationToken cancellationToken)
    {
        ResolveCalls++;
        return ValueTask.FromResult<string?>(null);
    }
}
