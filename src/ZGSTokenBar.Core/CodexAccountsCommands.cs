using System.Security.Cryptography;
using System.Text.Json;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Core;

public sealed class CodexAccountsException(string code, string message) : Exception(message)
{
    public string Code { get; } = code;
}

/// <summary>Both CLI profiles use the same local selection rules and encrypted store as the picker.</summary>
public static class CodexAccountsCommands
{
    private const int PageSize = 16;

    public static void Validate(CodexAccountsRequest request)
    {
        var files = request.Files ?? [];
        var ids = request.Ids ?? [];
        var valid = request.Action switch
        {
            "list" or "quota" => files.Length == 0 && ids.Length == 0 && !request.All,
            "preview" => ids.Length == 0 && !request.All,
            "sync" => files.Length == 0 && request.All != (ids.Length > 0) && request.Offset == 0,
            "import" => files.Length > 0 && request.All != (ids.Length > 0) && request.Offset == 0,
            "remove" => files.Length == 0 && ids.Length > 0 && !request.All && request.Offset == 0,
            _ => false,
        };
        if (!valid || request.Offset < 0 || ids.Length > ImportedCodexStore.Capacity
            || ids.Any(id => id is null || id.Length != 16 || !id.StartsWith("codex.", StringComparison.Ordinal)
                || id.Skip(6).Any(c => !char.IsAsciiHexDigitLower(c))) || files.Any(path => !LocalJsonFile(path)))
            throw new CodexAccountsException("invalid_arguments", "Invalid account options. See codex-accounts help.");
    }

    public static CodexAccountsResult Execute(string dataDirectory, CodexAccountsRequest request,
        QuotaSnapshot? snapshot = null, CancellationToken cancellationToken = default)
    {
        Validate(request);
        cancellationToken.ThrowIfCancellationRequested();
        try
        {
            var draft = new CockpitAccountImport(dataDirectory);
            var skipped = request.Files is { Length: > 0 } files ? draft.ReadExports(files) : 0;
            var fromCockpit = request.Action == "sync" || request.Action == "preview" && request.Files is not { Length: > 0 };
            if (fromCockpit) draft.ReadCockpit();
            var changed = 0;
            if (request.Action is "sync" or "import" or "remove")
            {
                var adding = request.Action != "remove";
                var choices = adding ? draft.Candidates : draft.Choices;
                var wanted = (request.Ids ?? []).ToHashSet(StringComparer.Ordinal);
                var selected = choices.Where(row => request.All || wanted.Contains(row.Selector)).ToArray();
                if (selected.GroupBy(row => row.Selector).Any(group => group.Count() > 1))
                    throw new CodexAccountsException("ambiguous_account", "The account selector is ambiguous.");
                if (adding && !request.All && selected.Length != wanted.Count)
                    throw new CodexAccountsException("account_not_found", "A selected account is missing from the source. Run preview again.");
                if (adding && selected.Length == 0)
                    throw new CodexAccountsException("no_importable_accounts", fromCockpit
                        ? "No supported subscription sign-ins were found in the local Cockpit account store."
                        : "The export contains no supported subscription sign-ins.");
                cancellationToken.ThrowIfCancellationRequested();
                if (selected.Length > 0) changed = adding ? draft.AddSelected(selected, upgradeToCockpitLink: request.Action == "sync") : draft.RemoveSelected(selected);
                draft = new CockpitAccountImport(dataDirectory);
            }

            var rows = request.Action switch
            {
                "preview" => draft.Candidates.Select(Row),
                "quota" => Quotas(draft.Choices, snapshot),
                _ => draft.Choices.Select(Row),
            };
            var ordered = rows.OrderBy(row => row.Id, StringComparer.Ordinal).ToArray();
            var page = ordered.Skip(request.Offset).Take(PageSize).ToArray();
            var next = (long)request.Offset + page.Length;
            return new(page, ordered.Length, next < ordered.Length ? (int)next : null, skipped, changed);
        }
        catch (CodexAccountsException) { throw; }
        catch (Exception e) when (e is IOException or JsonException or UnauthorizedAccessException or CryptographicException
            or InvalidDataException or ArgumentException or PlatformNotSupportedException)
        {
            throw new CodexAccountsException("account_store_error", "Could not read the local export or account store, or save the selection. Check the files and the 64-account limit.");
        }
    }

    private static bool LocalJsonFile(string? path)
    {
        if (string.IsNullOrWhiteSpace(path) || !Path.IsPathFullyQualified(path)
            || !path.EndsWith(".json", StringComparison.OrdinalIgnoreCase) || path.Any(char.IsControl)) return false;
        return !OperatingSystem.IsWindows() || (path.Length > 3 && char.IsAsciiLetter(path[0]) && path[1] == ':'
            && (path[2] is '\\' or '/') && !path.AsSpan(2).Contains(':'));
    }

    private static CodexAccountRow Row(CodexImportChoice choice) =>
        new(choice.Selector, choice.Label, choice.AlreadyImported, Source: Source(choice));

    private static string? Source(CodexImportChoice? choice) =>
        choice is null ? null : choice.CockpitLinked ? "cockpit" : "file";

    private static IEnumerable<CodexAccountRow> Quotas(IEnumerable<CodexImportChoice> choices, QuotaSnapshot? snapshot)
    {
        var saved = choices.ToDictionary(row => row.Selector, StringComparer.Ordinal);
        foreach (var card in snapshot?.Cards ?? [])
        {
            if (card.Provider != ProviderKind.Codex || card.IsService || !card.HasAccountIdentity) continue;
            var id = card.CodexAccountSelector ?? card.Key;
            var imported = saved.Remove(id, out var choice);
            if (!imported && card.CodexImport is not null && !card.Active) continue;
            var windows = card.Windows.Select(window => new CodexAccountWindow(window.Label, window.UsedPercent, window.ResetsAt)
            {
                PreviousReset = snapshot!.PreviousReset(card, window),
            }).ToArray();
            var status = card.CodexImport switch
            {
                CodexImportState.CockpitSignInRequired => "cockpit_sign_in_required",
                CodexImportState.SignInRequired => "sign_in_required",
                _ => windows.Any(window => window.UsedPercent is not null) ? "observed" : "unavailable",
            };
            yield return new(id, choice?.Label ?? card.AccountHint ?? card.DisplayLabel, imported, card.Active, card.Badge,
                status, card.CapturedAt ?? snapshot!.CapturedAt, windows, Source(choice));
        }
        foreach (var choice in saved.Values) yield return Row(choice) with { Status = "not_observed" };
    }
}
