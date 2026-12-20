using System.Threading;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal static class Program
{
    internal const string MutexName = @"Local\ZGSTokenBar.App.SingleInstance";
    internal const string DataDirectoryArgument = "--data-directory";
    private const string ActivationEventName = @"Local\ZGSTokenBar.App.Activate";

    [STAThread]
    private static void Main(string[] args)
    {
        // Before any window exists: log faults instead of showing the stock .NET exception dialog.
        AppDiagnostics.Install();
        var dataDirectory = ResolveDataDirectoryOverride(args);
        if (dataDirectory is not null)
            AppDiagnostics.LogPath = Path.Combine(dataDirectory, "diagnostics", "errors.log");
        var allowGlobalStartupRegistration = dataDirectory is null;
        if (HostJobLifetimeIsolation.TryRelaunchOutsideTerminatingJob(
                hasIsolatedDataRoot: !allowGlobalStartupRegistration,
                arguments: RelaunchArguments(args),
                report: StartupIsolationLog.WriteDefault))
        {
            return;
        }

        var openSettingsOnStart = args.Any(value =>
            string.Equals(value, "--settings", StringComparison.OrdinalIgnoreCase)
            || string.Equals(value, "settings", StringComparison.OrdinalIgnoreCase));
        var store = new AppSettingsStore(dataDirectory);
        var settingsAvailable = store.TryLoad(out var settings);
        if (allowGlobalStartupRegistration && settingsAvailable)
        {
            StartupManager.ReconcileRegistration(
                Environment.ProcessPath ?? Application.ExecutablePath,
                settings.OpenAtLogin);
        }
        using var activationEvent = new EventWaitHandle(
            false,
            EventResetMode.AutoReset,
            ActivationEventName);
        using var mutex = new Mutex(true, MutexName, out var firstInstance);
        if (!firstInstance)
        {
            activationEvent.Set();
            return;
        }

        // Developer capture mode: offscreen-render each ring's hover card from live data. An
        // environment variable (not an argument) so it survives the job-isolation relaunch.
        if (Environment.GetEnvironmentVariable("ZGSTOKENBAR_CAPTURE_HOVERS") is { } captureDirectory
            && Path.IsPathFullyQualified(captureDirectory))
        {
            BarForm.PendingHoverCaptureDirectory = captureDirectory;
        }

        ApplicationConfiguration.Initialize();
        var context = new QuotaApplicationContext(
            activationEvent,
            openSettingsOnStart,
            store,
            allowGlobalStartupRegistration);
        Application.Run(context);
    }

    internal static string? ResolveDataDirectoryArgument(IReadOnlyList<string> args)
    {
        for (var index = 0; index < args.Count; index++)
        {
            if (!string.Equals(
                    args[index],
                    DataDirectoryArgument,
                    StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }
            if (index + 1 >= args.Count
                || string.IsNullOrWhiteSpace(args[index + 1])
                || !Path.IsPathFullyQualified(args[index + 1]))
            {
                throw new ArgumentException($"{DataDirectoryArgument} requires a fully qualified path.");
            }
            return Path.GetFullPath(args[index + 1]);
        }
        return null;
    }

    internal static IReadOnlyList<string> RelaunchArguments(IReadOnlyList<string> args) => args
        .Where(value =>
            string.Equals(value, "--settings", StringComparison.OrdinalIgnoreCase)
            || string.Equals(value, "settings", StringComparison.OrdinalIgnoreCase))
        .ToArray();

    internal static string? ResolveDataDirectoryOverride(IReadOnlyList<string> args)
    {
        var argument = ResolveDataDirectoryArgument(args);
        if (argument is not null) return argument;
        var configured = Environment.GetEnvironmentVariable(
            AppSettingsStore.DataDirectoryEnvironmentVariable);
        return !string.IsNullOrWhiteSpace(configured)
            && Path.IsPathFullyQualified(configured)
                ? configured
                : null;
    }
}
