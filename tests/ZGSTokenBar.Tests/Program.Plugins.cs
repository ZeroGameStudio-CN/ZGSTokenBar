using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.Builtins;
using ZGSTokenBar.Host;
using ZGSTokenBar.PluginSdk;

internal partial class Program
{
    static void TestSettingsV2PluginMigration()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-settings-v2-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            const string original = """
                {
                  "enabledProviders": ["claude"],
                  "enableRadar": true,
                  "enableAiGatewayBalance": true,
                  "refreshMinutes": 7
                }
                """;
            var settingsPath = Path.Combine(directory, "settings.json");
            File.WriteAllText(settingsPath, original);
            var store = new AppSettingsStore(
                directory,
                Path.Combine(directory, "missing-legacy.json"));
            var loaded = store.Load();

            Equal(AppSettings.CurrentSchemaVersion, loaded.SchemaVersion, "settings schema migrated");
            Equal(true, loaded.IsPluginEnabled("zgstokenbar.provider.claude"), "Claude plugin migrated");
            Equal(false, loaded.IsPluginEnabled("zgstokenbar.provider.codex"), "disabled Codex migrated");
            Equal(false, loaded.IsPluginEnabled("zgstokenbar.usage.codex-local"), "Codex usage dependency migrated");
            Equal(false, loaded.PluginEnabled.ContainsKey("zgstokenbar.intelligence.radar"), "retired Radar flag is not migrated");
            Equal(true, loaded.IsPluginEnabled("zgstokenbar.provider.ai-gateway"), "AI Gateway plugin migrated");
            Equal(true, loaded.HasExplicitPluginEnablement("zgstokenbar.provider.ai-gateway"), "an enabled legacy gateway remains an explicit user choice");
            Equal(original, File.ReadAllText(settingsPath + ".v1.bak"), "v1 backup is exact");
            using var migrated = JsonDocument.Parse(File.ReadAllBytes(settingsPath));
            Equal(
                AppSettings.CurrentSchemaVersion,
                migrated.RootElement.GetProperty("schemaVersion").GetInt32(),
                "saved settings are v2");

            var legacyV2Directory = Path.Combine(directory, "legacy-v2");
            Directory.CreateDirectory(legacyV2Directory);
            const string legacyV2 = """
                {
                  "schemaVersion": 2,
                  "pluginEnabled": {
                    "test.provider": false,
                    "zgstokenbar.provider.ai-gateway": false
                  },
                  "enableAiGatewayBalance": false,
                  "enabledProviders": ["codex"]
                }
                """;
            var legacyV2Path = Path.Combine(legacyV2Directory, "settings.json");
            File.WriteAllText(legacyV2Path, legacyV2);
            var migratedLegacyV2 = new AppSettingsStore(legacyV2Directory).Load();
            Equal(false, migratedLegacyV2.IsPluginEnabled("test.provider"), "legacy v2 plugin off is retained");
            Equal(true, migratedLegacyV2.HasExplicitPluginEnablement("test.provider"), "v2 settings without provenance treat existing plugin choices as explicit");
            Equal(false, migratedLegacyV2.WasPluginAutoEnabled("test.provider"), "legacy v2 never fabricates auto-discovery provenance");
            Equal(false, migratedLegacyV2.HasExplicitPluginEnablement("zgstokenbar.provider.ai-gateway"), "retired gateway default-off remains eligible for one Harness discovery probe");
            Equal(legacyV2, File.ReadAllText(legacyV2Path + ".v2.bak"), "legacy v2 provenance migration keeps an exact backup");
            using (var migratedV2Document = JsonDocument.Parse(File.ReadAllBytes(legacyV2Path)))
            {
                Equal(2, migratedV2Document.RootElement.GetProperty("schemaVersion").GetInt32(), "provenance fields remain rollback-compatible schema v2");
                Equal(true, migratedV2Document.RootElement.TryGetProperty("pluginEnablementDecisions", out _), "migrated v2 writes explicit-decision provenance");
                Equal(true, migratedV2Document.RootElement.TryGetProperty("autoEnabledPlugins", out _), "migrated v2 writes automatic provenance");
            }

            var transitionalV3Directory = Path.Combine(directory, "transitional-v3");
            Directory.CreateDirectory(transitionalV3Directory);
            const string transitionalV3 = """
                {
                  "schemaVersion": 3,
                  "pluginEnabled": {
                    "test.provider": true
                  },
                  "pluginEnablementDecisions": [],
                  "autoEnabledPlugins": ["test.provider"]
                }
                """;
            var transitionalV3Path = Path.Combine(transitionalV3Directory, "settings.json");
            File.WriteAllText(transitionalV3Path, transitionalV3);
            var downgradedV3 = new AppSettingsStore(transitionalV3Directory).Load();
            Equal(2, downgradedV3.SchemaVersion, "transitional schema v3 is normalized back to v2");
            Equal(true, downgradedV3.WasPluginAutoEnabled("test.provider"), "transitional v3 keeps valid auto-discovery provenance");
            Equal(false, downgradedV3.HasExplicitPluginEnablement("test.provider"), "transitional v3 does not turn auto enablement into an explicit choice");
            Equal(transitionalV3, File.ReadAllText(transitionalV3Path + ".v3.bak"), "transitional v3 downgrade keeps an exact backup");
             Equal(
                 true,
                 new SettingsMigrationManager(transitionalV3Directory).Status().V3BackupExists,
                 "migration status exposes the transitional v3 backup");
            using (var downgradedV3Document = JsonDocument.Parse(File.ReadAllBytes(transitionalV3Path)))
            {
                Equal(2, downgradedV3Document.RootElement.GetProperty("schemaVersion").GetInt32(), "transitional settings are persisted with rollback-compatible schema v2");
            }

            var blockedMigrationDirectory = Path.Combine(directory, "blocked-migration");
            Directory.CreateDirectory(blockedMigrationDirectory);
            var blockedMigrationPath = Path.Combine(blockedMigrationDirectory, "settings.json");
            File.WriteAllText(blockedMigrationPath, transitionalV3);
            using (var migrationLock = new FileStream(
                       blockedMigrationPath,
                       FileMode.Open,
                       FileAccess.Read,
                       FileShare.Read))
            {
                var blockedMigration = new AppSettingsStore(blockedMigrationDirectory).Load();
                Equal(2, blockedMigration.SchemaVersion, "temporarily blocked migration still returns valid normalized settings");
                Equal(true, blockedMigration.WasPluginAutoEnabled("test.provider"), "blocked migration keeps in-memory provenance instead of resetting defaults");
                Equal(false, File.Exists(blockedMigrationPath + ".corrupt.bak"), "a migration write lock is never misclassified as corrupt settings");
            }

            var manager = new SettingsMigrationManager(directory);
            Equal(true, manager.Status().V1BackupExists, "migration status sees v1 backup");
            manager.RestoreV1();
            Equal(original, File.ReadAllText(settingsPath), "restore returns exact v1 settings");
            var rollbackPath = settingsPath + ".v2.rollback";
            Equal(true, File.Exists(rollbackPath), "v2 rollback is preserved");
            var firstRollback = File.ReadAllText(rollbackPath);
            Equal(false, string.Equals(firstRollback, original, StringComparison.Ordinal), "initial rollback holds migrated v2 settings");
            manager.RestoreV1();
            Equal(firstRollback, File.ReadAllText(rollbackPath), "repeating RestoreV1 does not overwrite the saved v2 rollback with v1 settings");
            var lockPath = Path.Combine(directory, ".settings.json.wmt.lock");
            using (new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None))
            {
                var threwBusy = false;
                try { manager.RestoreV1(); }
                catch (IOException) { threwBusy = true; }
                Equal(true, threwBusy, "RestoreV1 respects the shared settings write lock");
            }
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestProviderLocalCredentialAutoDiscovery()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-provider-discovery-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            var provider = new LocalProbeTestPlugin(
                "test.provider",
                hasCredentials: true,
                canProbe: true);
            var dependent = new LocalProbeTestPlugin(
                "test.usage",
                hasCredentials: false,
                canProbe: false,
                requires: ["test.provider"]);
            var settings = new AppSettings();
            settings.Normalize();
            Equal(
                true,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        settings,
                        [provider, dependent],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "fresh settings auto-enable a locally detected Provider");
            Equal(true, settings.IsPluginEnabled("test.provider"), "detected Provider is enabled");
            Equal(true, settings.IsPluginEnabled("test.usage"), "Provider-dependent local usage is enabled");
            Equal(true, settings.WasPluginAutoEnabled("test.provider"), "Provider enablement records automatic provenance");
            Equal(true, settings.WasPluginAutoEnabled("test.usage"), "dependent enablement records automatic provenance");
            Equal(false, settings.HasExplicitPluginEnablement("test.provider"), "automatic discovery never impersonates a user choice");
            Equal(1, provider.ProbeCalls, "fresh Provider is probed exactly once");
            Equal(1, provider.StartCalls, "local probe runs inside the normal plugin lifecycle");
            Equal(1, provider.StopCalls, "local probe stops the plugin after discovery");

            var reloaded = store.Load();
            Equal(true, reloaded.WasPluginAutoEnabled("test.provider"), "automatic provenance survives restart");
            Equal(
                false,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        reloaded,
                        [provider, dependent],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "already-discovered Providers are not reprobed on every start");
            Equal(1, provider.ProbeCalls, "restart reuses the automatic decision without touching credentials again");

            var requiredBase = new LocalProbeTestPlugin(
                "test.required-base",
                hasCredentials: false,
                canProbe: false);
            var requiringProvider = new LocalProbeTestPlugin(
                "test.requires-base",
                hasCredentials: true,
                canProbe: true,
                requires: [requiredBase.Manifest.Id]);
            var dependencySettings = new AppSettings();
            dependencySettings.Normalize();
            Equal(
                true,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        dependencySettings,
                        [requiringProvider, requiredBase],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "discovery enables a plugin's required dependency closure");
            Equal(true, dependencySettings.IsPluginEnabled(requiringProvider.Manifest.Id), "requiring plugin is enabled");
            Equal(true, dependencySettings.IsPluginEnabled(requiredBase.Manifest.Id), "required dependency is enabled");

            var explicitlyBlockedSettings = new AppSettings();
            explicitlyBlockedSettings.Normalize();
            explicitlyBlockedSettings.SetPluginEnabled(requiredBase.Manifest.Id, false);
            Equal(
                false,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        explicitlyBlockedSettings,
                        [requiringProvider, requiredBase],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "explicitly disabled required dependencies fail closed");
            Equal(false, explicitlyBlockedSettings.IsPluginEnabled(requiringProvider.Manifest.Id), "blocked dependency prevents auto-enable");

            var explicitlyDisabledProvider = new LocalProbeTestPlugin(
                "test.provider",
                hasCredentials: true,
                canProbe: true);
            var explicitlyDisabled = new AppSettings();
            explicitlyDisabled.Normalize();
            explicitlyDisabled.SetPluginEnabled("test.provider", false);
            Equal(
                false,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        explicitlyDisabled,
                        [explicitlyDisabledProvider, dependent],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "an explicit off decision wins over local credential discovery");
            Equal(0, explicitlyDisabledProvider.ProbeCalls, "explicitly disabled Providers do not inspect local credentials");
            Equal(false, explicitlyDisabled.IsPluginEnabled("test.provider"), "explicit Provider off remains disabled");

            var missingProvider = new LocalProbeTestPlugin(
                "test.missing-provider",
                hasCredentials: false,
                canProbe: true);
            var missingSettings = new AppSettings();
            missingSettings.Normalize();
            Equal(
                false,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        missingSettings,
                        [missingProvider],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "missing local credentials leave a Provider disabled");
            Equal(false, missingSettings.IsPluginEnabled("test.missing-provider"), "missing Provider is not fabricated");
            Equal(1, missingProvider.ProbeCalls, "missing-provider discovery is still a single local-only probe");

            var throwingProvider = new LocalProbeTestPlugin(
                "test.throwing-provider",
                hasCredentials: false,
                canProbe: true,
                throwOnProbe: true);
            var throwingSettings = new AppSettings();
            throwingSettings.Normalize();
            Equal(
                false,
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        throwingSettings,
                        [throwingProvider],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "unexpected optional-probe failures remain best-effort");
            Equal(false, throwingSettings.IsPluginEnabled("test.throwing-provider"), "throwing probes fail closed without enabling a Provider");
            Equal(1, throwingProvider.StopCalls, "throwing probes still stop their plugin lifecycle");

            var blockedSaveDirectory = Path.Combine(directory, "blocked-save");
            Directory.CreateDirectory(blockedSaveDirectory);
            Directory.CreateDirectory(Path.Combine(blockedSaveDirectory, "settings.json"));
            var blockedSaveStore = new AppSettingsStore(blockedSaveDirectory);
            var blockedSaveProvider = new LocalProbeTestPlugin(
                "test.blocked-save-provider",
                hasCredentials: true,
                canProbe: true);
            var blockedSaveSettings = new AppSettings();
            blockedSaveSettings.Normalize();
            Equal(
                false,
                PluginAutoDiscovery.ApplyAsync(
                        blockedSaveStore,
                        blockedSaveSettings,
                        [blockedSaveProvider],
                        CancellationToken.None)
                    .GetAwaiter()
                    .GetResult(),
                "settings persistence failures do not terminate startup discovery");
            Equal(false, blockedSaveSettings.IsPluginEnabled("test.blocked-save-provider"), "failed persistence restores in-memory plugin enablement");
            Equal(false, blockedSaveSettings.WasPluginAutoEnabled("test.blocked-save-provider"), "failed persistence restores automatic provenance");

            using var cancellation = new CancellationTokenSource();
            var detectedBeforeCancellation = new LocalProbeTestPlugin(
                "test.a-detected",
                hasCredentials: true,
                canProbe: true);
            var cancellingProvider = new LocalProbeTestPlugin(
                "test.z-cancelling",
                hasCredentials: false,
                canProbe: true,
                cancelOnProbe: cancellation);
            var cancelledSettings = new AppSettings();
            cancelledSettings.Normalize();
            try
            {
                PluginAutoDiscovery.ApplyAsync(
                        store,
                        cancelledSettings,
                        [detectedBeforeCancellation, cancellingProvider],
                        cancellation.Token)
                    .GetAwaiter()
                    .GetResult();
                throw new InvalidOperationException("Cancelled discovery should propagate cancellation.");
            }
            catch (OperationCanceledException)
            {
            }
            Equal(false, cancelledSettings.IsPluginEnabled("test.a-detected"), "cancelled discovery restores earlier in-memory enablement");
            Equal(false, cancelledSettings.WasPluginAutoEnabled("test.a-detected"), "cancelled discovery restores earlier provenance");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestBundledPluginExtraction()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-bundled-plugin-extraction-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var bytes = Encoding.UTF8.GetBytes("bundled-provider-fixture");
            var packagePath = Path.Combine(directory, "fixture.zgsplugin");
            using var input = new MemoryStream(bytes, writable: false);
            var digest = BundledPluginInstaller.ExtractPackage(input, packagePath);

            Equal(Convert.ToHexString(SHA256.HashData(bytes)), digest, "bundle digest is calculated while copying");
            using var exclusiveReader = new FileStream(
                packagePath,
                FileMode.Open,
                FileAccess.Read,
                FileShare.None);
            Equal(bytes.Length, exclusiveReader.Length, "bundle output is closed before package verification");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestPluginProfileStateRedaction()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-profile-state-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var configuration = new Dictionary<string, JsonElement>(StringComparer.Ordinal)
            {
                ["endpoint"] = JsonSerializer.SerializeToElement("https://safe.example"),
                ["apiKey"] = JsonSerializer.SerializeToElement("top-level-api-key"),
                ["authorizationHeader"] = JsonSerializer.SerializeToElement("top-level-authorization"),
                ["cookie"] = JsonSerializer.SerializeToElement("top-level-cookie"),
                ["connection"] = JsonSerializer.SerializeToElement(new
                {
                    endpoint = "https://nested.example",
                    api_key = "nested-api-key",
                    items = new[]
                    {
                        new { mode = "safe", password = "nested-password" },
                    },
                }),
            };
            var profile = new EffectiveProfile(
                1,
                "audit",
                [],
                [new ProfilePlugin("test.plugin", "1.0.0", true, 0, configuration)]);

            ProfileStateStore.SaveLastKnownGood(directory, profile);

            var serialized = File.ReadAllText(Path.Combine(directory, "profile.last-known-good.json"));
            foreach (var secret in new[]
                     {
                         "top-level-api-key",
                         "top-level-authorization",
                         "top-level-cookie",
                         "nested-api-key",
                         "nested-password",
                     })
            {
                Equal(false, serialized.Contains(secret, StringComparison.Ordinal), $"profile state removes {secret}");
            }
            Equal(true, serialized.Contains("https://safe.example", StringComparison.Ordinal), "safe top-level profile configuration remains");
            Equal(true, serialized.Contains("https://nested.example", StringComparison.Ordinal), "safe nested profile configuration remains");
            Equal(true, serialized.Contains("\"mode\":\"safe\"", StringComparison.Ordinal), "safe array configuration remains");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestPluginMalformedManifestRejection()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-plugin-package-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var packagePath = Path.Combine(directory, "malformed.zgsplugin");
            var manifest = new PluginManifest(
                1,
                "test.plugin",
                "1.0.0",
                ZgsHostApi.Major,
                ZgsHostApi.Minor,
                PluginRuntime.Process,
                false,
                "test.plugin",
                [],
                false,
                0,
                [])
            {
                Entrypoint = "plugin.exe",
                Files = [null!],
                HandshakeTimeoutSeconds = 1,
                CallTimeoutSeconds = 1,
                DisposeTimeoutSeconds = 1,
            };
            using (var archive = System.IO.Compression.ZipFile.Open(
                       packagePath,
                       System.IO.Compression.ZipArchiveMode.Create))
            {
                var manifestEntry = archive.CreateEntry("plugin-manifest.v1.json");
                using (var output = manifestEntry.Open())
                {
                    output.Write(JsonSerializer.SerializeToUtf8Bytes(
                        manifest,
                        PluginSdkJsonContext.Default.PluginManifest));
                }
                using var pluginOutput = archive.CreateEntry("plugin.exe").Open();
                pluginOutput.WriteByte(0);
            }
            var digest = Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(packagePath)));
            try
            {
                new PluginPackageManager(directory).Install(packagePath, digest);
                throw new InvalidOperationException("Malformed plugin manifest should be rejected.");
            }
            catch (PluginTrustException exception)
            {
                Equal("Process plugin manifest is incompatible.", exception.SafeMessage, "malformed plugin manifest fails through the trust boundary");
            }

            var firstPackage = Path.Combine(directory, "same-version-first.zgsplugin");
            var secondPackage = Path.Combine(directory, "same-version-second.zgsplugin");
            var firstDigest = CreateTestProcessPluginPackage(
                firstPackage,
                "test.same-version",
                "1.0.0",
                "first executable");
            var secondDigest = CreateTestProcessPluginPackage(
                secondPackage,
                "test.same-version",
                "1.0.0",
                "different executable");
            var manager = new PluginPackageManager(directory);
            var firstInstalled = manager.EnsureInstalled(firstPackage, firstDigest);
            try
            {
                manager.EnsureInstalled(secondPackage, secondDigest);
                throw new InvalidOperationException("A conflicting same-version package should be rejected.");
            }
            catch (PluginTrustException exception)
            {
                Equal(
                    "Installed plugin version does not match the supplied package.",
                    exception.SafeMessage,
                    "same ID/version packages must match the supplied canonical manifest");
            }
            Equal(
                "first executable",
                File.ReadAllText(Path.Combine(firstInstalled.Path, "plugin.exe")),
                "same-version conflicts never overwrite the trusted installed bytes");
            manager.RecordBundledInstallFailure(
                "test.same-version.bundle",
                "test.same-version",
                "1.0.0");
            Equal(
                false,
                manager.LoadProcessPlugins().Any(plugin => plugin.Manifest.Id == "test.same-version"),
                "a bundled same-version trust conflict cannot remain active behind its warning");
            manager.ClearBundledInstallFailure("test.same-version.bundle");

            var marker = manager.RecordBundledInstallFailure(
                "test.bundle.resource",
                "test.bundled-provider",
                "1.2.3");
            Equal(false, marker.Valid, "bundle trust failures are recorded as invalid status");
            Equal("trust_failed", marker.Error, "bundle failure marker exposes a safe diagnostic code");
            var doctorMarker = manager.InspectInstalled().Single(status =>
                status.PluginId == "test.bundled-provider"
                && status.Version == "1.2.3"
                && status.Error == "trust_failed");
            Equal(false, doctorMarker.Valid, "plugin doctor inspection includes persisted bundle failures");
            manager.ClearBundledInstallFailure("test.bundle.resource");
            Equal(
                false,
                manager.InspectInstalled().Any(status =>
                    status.PluginId == "test.bundled-provider"
                    && status.Version == "1.2.3"
                    && status.Error == "trust_failed"),
                "successful bundle reconciliation clears its prior diagnostic marker");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static string CreateTestProcessPluginPackage(
        string packagePath,
        string pluginId,
        string version,
        string executableContents)
    {
        var executable = Encoding.UTF8.GetBytes(executableContents);
        var executableDigest = Convert.ToHexString(SHA256.HashData(executable));
        var manifest = new PluginManifest(
            1,
            pluginId,
            version,
            ZgsHostApi.Major,
            ZgsHostApi.Minor,
            PluginRuntime.Process,
            false,
            pluginId,
            ["usage"],
            false,
            0,
            [])
        {
            Entrypoint = "plugin.exe",
            Files = [new PluginPackageFile("plugin.exe", executable.Length, executableDigest)],
            HandshakeTimeoutSeconds = 1,
            CallTimeoutSeconds = 1,
            DisposeTimeoutSeconds = 1,
        };
        using (var archive = System.IO.Compression.ZipFile.Open(
                   packagePath,
                   System.IO.Compression.ZipArchiveMode.Create))
        {
            var manifestEntry = archive.CreateEntry("plugin-manifest.v1.json");
            using (var output = manifestEntry.Open())
            {
                output.Write(JsonSerializer.SerializeToUtf8Bytes(
                    manifest,
                    PluginSdkJsonContext.Default.PluginManifest));
            }
            using var executableOutput = archive.CreateEntry("plugin.exe").Open();
            executableOutput.Write(executable);
        }
        return Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(packagePath)));
    }

    static void TestPluginFilesystemFaultIsolation()
    {
        var catalogDirectory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-plugin-catalog-fault-{Guid.NewGuid():N}");
        Directory.CreateDirectory(catalogDirectory);
        try
        {
            var pluginsPath = Path.Combine(catalogDirectory, "plugins");
            File.WriteAllText(pluginsPath, "occupied");
            var manager = new PluginPackageManager(catalogDirectory);
            var failure = manager.InspectInstalled().Single();
            Equal(false, failure.Valid, "a non-directory plugin catalog is reported as invalid");
            Equal("trust_failed", failure.Error, "plugin catalog faults expose only the safe trust code");
            Equal(0, manager.LoadProcessPlugins().Count, "plugin catalog faults load no process Providers");
            var bundleFailure = manager.RecordBundledInstallFailure(
                "test.unwritable.bundle",
                "test.optional-provider",
                "1.0.0");
            Equal(false, bundleFailure.Valid, "an unwritable diagnostic root still returns a visible invalid bundle status");
        }
        finally
        {
            Directory.Delete(catalogDirectory, recursive: true);
        }

        var hostDirectory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-plugin-data-fault-{Guid.NewGuid():N}");
        Directory.CreateDirectory(Path.Combine(hostDirectory, "plugin-data"));
        File.WriteAllText(
            Path.Combine(hostDirectory, "plugin-data", "zgstokenbar.provider.claude"),
            "occupied");
        var plugins = GeneratedBuiltinPluginRegistry.Create();
        var host = new ZgsTokenBarHost(
            plugins,
            BuiltinProfiles.Headless(new Dictionary<string, bool>(StringComparer.Ordinal)
            {
                ["zgstokenbar.metrics.system"] = true,
                ["zgstokenbar.provider.claude"] = true,
                ["zgstokenbar.provider.codex"] = false,
                ["zgstokenbar.usage.codex-local"] = false,
            }),
            "test",
            hostDirectory);
        try
        {
            host.StartAsync().AsTask().GetAwaiter().GetResult();
            var status = host.DescribePlugin("zgstokenbar.provider.claude")
                ?? throw new InvalidOperationException("Claude plugin status is missing.");
            Equal(PluginHealthCode.Unavailable, status.Health.Code, "optional Provider data-root faults remain visible");
            Equal(false, status.Health.Connected, "optional Provider data-root faults do not report a connection");
        }
        finally
        {
            host.DisposeAsync().AsTask().GetAwaiter().GetResult();
            Directory.Delete(hostDirectory, recursive: true);
        }
    }

    static void TestOptionalPluginCatalogIsolation()
    {
        var builtins = GeneratedBuiltinPluginRegistry.Create();
        var duplicateId = new LocalProbeTestPlugin(
            "zgstokenbar.provider.claude",
            false,
            false);
        var duplicateNamespace = new LocalProbeTestPlugin(
            "test.optional.namespace-conflict",
            false,
            false,
            commandNamespace: "claude");
        var dependency = new LocalProbeTestPlugin(
            "test.optional.dependent",
            false,
            false,
            requires: ["test.optional.base"]);
        var dependencyBase = new LocalProbeTestPlugin(
            "test.optional.base",
            false,
            false);
        var orphan = new LocalProbeTestPlugin(
            "test.optional.orphan",
            false,
            false,
            requires: ["test.optional.missing"]);
        var selection = PluginCatalogComposer.SelectOptional(
            builtins,
            [duplicateId, duplicateNamespace, dependency, dependencyBase, orphan]);
        Equal(
            true,
            selection.Accepted.Contains(dependencyBase)
                && selection.Accepted.Contains(dependency),
            "compatible optional dependencies are composed regardless of candidate order");
        Equal(
            true,
            selection.Rejected.Contains(duplicateId)
                && selection.Rejected.Contains(duplicateNamespace)
                && selection.Rejected.Contains(orphan),
            "ID, command namespace, and missing-dependency conflicts fail closed");
        Equal(
            0,
            PluginValidation.ValidateCatalog(
                builtins.Concat(selection.Accepted).Select(plugin => plugin.Manifest).ToArray()).Count,
            "the selected desktop catalog remains valid");
    }

    static void TestOptionalPluginRuntimeCatalogIsolation()
    {
        var basePlugin = new RuntimeCatalogTestPlugin(
            "test.runtime.base",
            "runtime-base",
            PluginRuntime.Builtin,
            publishOnStart: false,
            "test.runtime.shared-command",
            "test.runtime.shared-settings");
        var optionalPlugin = new RuntimeCatalogTestPlugin(
            "test.runtime.optional",
            "runtime-optional",
            PluginRuntime.Process,
            publishOnStart: true,
            "test.runtime.shared-command",
            "test.runtime.shared-settings");
        var profile = new EffectiveProfile(
            1,
            "test",
            [],
            [
                new ProfilePlugin(
                    basePlugin.Manifest.Id,
                    basePlugin.Manifest.Version,
                    true,
                    basePlugin.Manifest.Order,
                    new Dictionary<string, JsonElement>(StringComparer.Ordinal)),
                new ProfilePlugin(
                    optionalPlugin.Manifest.Id,
                    optionalPlugin.Manifest.Version,
                    true,
                    optionalPlugin.Manifest.Order,
                    new Dictionary<string, JsonElement>(StringComparer.Ordinal)),
            ]);
        var dataRoot = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-runtime-catalog-{Guid.NewGuid():N}");
        var host = new ZgsTokenBarHost(
            [basePlugin, optionalPlugin],
            profile,
            "test",
            dataRoot,
            persistProfileState: false);
        try
        {
            host.StartAsync().AsTask().GetAwaiter().GetResult();
            var status = host.DescribePlugin(optionalPlugin.Manifest.Id)
                ?? throw new InvalidOperationException("Optional runtime plugin status is missing.");
            Equal(PluginHealthCode.TrustFailed, status.Health.Code, "runtime catalog conflicts fail closed");
            Equal(1, optionalPlugin.StopCalls, "the conflicting optional process is stopped immediately");
            Equal(0, status.Commands.Count, "rejected runtime commands are removed from the host catalog");
            Equal(0, status.Settings.Count, "rejected runtime settings are removed from the host catalog");
        }
        finally
        {
            host.DisposeAsync().AsTask().GetAwaiter().GetResult();
            if (Directory.Exists(dataRoot)) Directory.Delete(dataRoot, recursive: true);
        }

        var dynamicBase = new RuntimeCatalogTestPlugin(
            "test.runtime.dynamic-base",
            "runtime-dynamic-base",
            PluginRuntime.Builtin,
            publishOnStart: false,
            "test.runtime.dynamic-command",
            "test.runtime.dynamic-settings");
        var dynamicOptional = new RuntimeCatalogTestPlugin(
            "test.runtime.dynamic-optional",
            "runtime-dynamic-optional",
            PluginRuntime.Process,
            publishOnStart: true,
            "test.runtime.dynamic-command",
            "test.runtime.dynamic-settings");
        var dynamicProfile = new EffectiveProfile(
            1,
            "test",
            [],
            [
                new ProfilePlugin(
                    dynamicBase.Manifest.Id,
                    dynamicBase.Manifest.Version,
                    true,
                    dynamicBase.Manifest.Order,
                    new Dictionary<string, JsonElement>(StringComparer.Ordinal)),
                new ProfilePlugin(
                    dynamicOptional.Manifest.Id,
                    dynamicOptional.Manifest.Version,
                    false,
                    dynamicOptional.Manifest.Order,
                    new Dictionary<string, JsonElement>(StringComparer.Ordinal)),
            ]);
        var dynamicRoot = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-runtime-enable-{Guid.NewGuid():N}");
        var dynamicHost = new ZgsTokenBarHost(
            [dynamicBase, dynamicOptional],
            dynamicProfile,
            "test",
            dynamicRoot,
            persistProfileState: false);
        try
        {
            dynamicHost.StartAsync().AsTask().GetAwaiter().GetResult();
            try
            {
                dynamicHost.SetEnabledAsync(
                        dynamicOptional.Manifest.Id,
                        true,
                        dynamicHost.Describe().Revisions.ConfigRevision,
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                throw new InvalidOperationException("Conflicting optional Provider was enabled.");
            }
            catch (HostCommandException exception)
            {
                Equal("trust_failed", exception.Code, "dynamic runtime conflicts return a safe trust failure");
            }
            var status = dynamicHost.DescribePlugin(dynamicOptional.Manifest.Id)
                ?? throw new InvalidOperationException("Dynamic optional Provider status is missing.");
            Equal(false, status.Enabled, "failed dynamic enablement restores the disabled state");
            Equal(1, dynamicOptional.StopCalls, "failed dynamic enablement stops the conflicting process");
            Equal(0, status.Commands.Count, "failed dynamic commands do not leak into the host catalog");
            Equal(0, status.Settings.Count, "failed dynamic settings do not leak into the host catalog");
        }
        finally
        {
            dynamicHost.DisposeAsync().AsTask().GetAwaiter().GetResult();
            if (Directory.Exists(dynamicRoot)) Directory.Delete(dynamicRoot, recursive: true);
        }
    }

    static void TestPluginHostCatalog()
    {
        var directory = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-plugin-host-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        var plugins = GeneratedBuiltinPluginRegistry.Create();
        try
        {
            Equal(5, plugins.Count, "typed built-in plugins registered");
            Equal(0, PluginValidation.ValidateCatalog(
                plugins.Select(plugin => plugin.Manifest).ToArray()).Count,
                "built-in catalog validates");
            Equal(
                "zgstokenbar.metrics.system",
                plugins.OrderBy(plugin => plugin.Manifest.Order).First().Manifest.Id,
                "required base plugin is first");

            var host = new ZgsTokenBarHost(
                plugins,
                BuiltinProfiles.Headless(new Dictionary<string, bool>(StringComparer.Ordinal)
                {
                    ["zgstokenbar.provider.claude"] = true,
                    ["zgstokenbar.provider.codex"] = true,
                    ["zgstokenbar.usage.codex-local"] = true,
                }),
                "test",
                directory);
            try
            {
                host.StartAsync().AsTask().GetAwaiter().GetResult();
                host.RefreshPluginAsync(
                        "zgstokenbar.metrics.system",
                        "test",
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                var snapshot = host.Snapshot(includeValues: true);
                var system = snapshot.Plugins.Single(plugin =>
                    plugin.PluginId == "zgstokenbar.metrics.system");
                Equal(1L, system.DataRevision, "plugin data revision increments");
                Equal(1, system.Cards?.Count ?? 0, "system plugin contributes one card");
                Equal(1L, snapshot.Revisions.Revision, "global revision increments");

                host.SetEnabledAsync(
                        "zgstokenbar.metrics.system",
                        false,
                        snapshot.Revisions.ConfigRevision,
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                Equal(
                    false,
                    host.ListPlugins().Single(plugin => plugin.Manifest.Id == "zgstokenbar.metrics.system").Enabled,
                    "system metrics plugin can be disabled independently");

                const string radarPluginId = "zgstokenbar.provider.claude";
                var capturedAt = DateTimeOffset.Parse("2026-08-23T08:00:00Z");
                host.Publish(new PluginDataSnapshot(
                    radarPluginId,
                    capturedAt,
                    new(
                        PluginHealthCode.Current,
                        true,
                        false,
                        capturedAt,
                        "radar.current"),
                    [
                        new(
                            "card.radar-a",
                            radarPluginId,
                            "radar",
                            ContributionKind.Metric,
                            0,
                            "radar.a",
                            "radar.icon",
                            "accent.radar",
                            [new("radar.value", new("integer", Integer: 1))]),
                        new(
                            "card.radar-b",
                            radarPluginId,
                            "radar",
                            ContributionKind.Metric,
                            1,
                            "radar.b",
                            "radar.icon",
                            "accent.radar",
                            [new("radar.value", new("integer", Integer: 2))]),
                    ],
                    []));
                var radarPage = host.ReadPluginData(radarPluginId, null, 1);
                Equal(true, radarPage.NextCursor is not null, "multi-item plugin data creates a cursor");
                var cursors = Enumerable.Range(0, 257)
                    .Select(_ => host.ReadPluginData(radarPluginId, null, 1).NextCursor!)
                    .ToArray();
                try
                {
                    host.ReadPluginData(radarPluginId, cursors[0], 1);
                    throw new InvalidOperationException("The oldest abandoned cursor should be evicted.");
                }
                catch (HostCommandException exception)
                {
                    Equal("data_changed", exception.Code, "abandoned pagination cursors are bounded");
                }
                var retainedCursorPage = host.ReadPluginData(radarPluginId, cursors[^1], 1);
                Equal(1, retainedCursorPage.Items.Count, "the newest pagination cursor remains usable");
                var beforeRadarDisable = host.Describe().Revisions;
                host.SetEnabledAsync(
                        radarPluginId,
                        false,
                        beforeRadarDisable.ConfigRevision,
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                var afterRadarDisable = host.Describe().Revisions;
                Equal(
                    beforeRadarDisable.DataRevisions[radarPluginId] + 1,
                    afterRadarDisable.DataRevisions[radarPluginId],
                    "plugin disable increments its data revision");
                try
                {
                    host.ReadPluginData(radarPluginId, radarPage.NextCursor, 1);
                    throw new InvalidOperationException("Old cursor should be invalid after plugin disable.");
                }
                catch (HostCommandException exception)
                {
                    Equal("data_changed", exception.Code, "plugin disable invalidates existing cursors");
                }
                host.SetEnabledAsync(
                        radarPluginId,
                        false,
                        afterRadarDisable.ConfigRevision,
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                var afterNoOpDisable = host.Describe().Revisions;
                Equal(afterRadarDisable.Revision, afterNoOpDisable.Revision, "idempotent disable keeps global revision");
                Equal(
                    afterRadarDisable.DataRevisions[radarPluginId],
                    afterNoOpDisable.DataRevisions[radarPluginId],
                    "idempotent disable keeps data revision");

                try
                {
                    host.SetEnabledAsync(
                            "zgstokenbar.provider.codex",
                            false,
                            host.Describe().Revisions.ConfigRevision,
                            CancellationToken.None)
                        .AsTask()
                        .GetAwaiter()
                        .GetResult();
                    throw new InvalidOperationException("Enabled dependent should block disable.");
                }
                catch (HostCommandException exception)
                {
                    Equal("plugin_required", exception.Code, "enabled dependent blocks disable");
                }
                host.SetEnabledAsync(
                        "zgstokenbar.usage.codex-local",
                        false,
                        host.Describe().Revisions.ConfigRevision,
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                host.SetEnabledAsync(
                        "zgstokenbar.provider.codex",
                        false,
                        host.Describe().Revisions.ConfigRevision,
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                Equal(false, host.DescribePlugin("zgstokenbar.provider.codex")?.Enabled, "dependency-order disable succeeds");
            }
            finally
            {
                host.DisposeAsync().AsTask().GetAwaiter().GetResult();
            }
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestPluginRequestIdValidation()
    {
        Equal(false, PluginValidation.IsRequestId(null), "null request IDs are invalid");
        Equal(false, PluginValidation.IsRequestId(string.Empty), "empty request IDs are invalid");
        Equal(false, PluginValidation.IsRequestId(new string('a', 65)), "oversized request IDs are invalid");
        Equal(false, PluginValidation.IsRequestId("line\nbreak"), "control characters are invalid in request IDs");
        Equal(true, PluginValidation.IsRequestId("request-123"), "printable request IDs remain valid");
    }
}
