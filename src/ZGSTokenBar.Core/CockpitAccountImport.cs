using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace ZGSTokenBar.Core;

public sealed record CodexImportChoice(string AccountId, string Label, bool AlreadyImported)
{
    public string Selector => CodexQuotaService.AccountSelector(AccountId);
    public bool CockpitLinked { get; init; }
    public override string ToString() => Label;
}

/// <summary>A local draft of the user's account selection.</summary>
public sealed class CockpitAccountImport
{
    private readonly ImportedCodexStore _store;
    private readonly Dictionary<string, CodexImportChoice> _choices;
    private readonly Dictionary<string, ImportedCodexLogin> _candidates = new(StringComparer.Ordinal);
    public IReadOnlyCollection<CodexImportChoice> Choices => _choices.Values;
    internal IEnumerable<CodexImportChoice> Candidates => _candidates.Keys.Select(id => _choices[id]);

    internal int AddSelected(IEnumerable<CodexImportChoice> choices, bool upgradeToCockpitLink = false) =>
        _store.SaveSelection([], choices.Select(choice => _candidates[choice.AccountId]), upgradeToCockpitLink);

    internal int RemoveSelected(IEnumerable<CodexImportChoice> choices) =>
        _store.SaveSelection(choices.Select(choice => choice.AccountId), []);

    public CockpitAccountImport(string dataDirectory)
    {
        _store = new(dataDirectory);
        _choices = _store.Read().Values.Select(row => Choice(row, true))
            .ToDictionary(row => row.AccountId, StringComparer.Ordinal);
    }

    public int ReadCockpit()
    {
        var home = CockpitCodexQuotaReader.DefaultHome();
        var accounts = CockpitCodexQuotaReader.Discover(home, DateTimeOffset.UtcNow).DistinctBy(account => account.AccountId);
        var count = 0;
        foreach (var account in accounts)
        {
            count++;
            var id = account.AccountId!;
            if (_candidates.ContainsKey(id)) continue;
            var link = new ImportedCodexLogin(id, account.Email, account.Plan, "", "", "", null) { CockpitLinked = true };
            var existing = _choices.GetValueOrDefault(id);
            _candidates.Add(id, link);
            if (existing?.AlreadyImported != true || existing.CockpitLinked) _choices[id] = Choice(link, existing?.AlreadyImported == true);
        }
        return count;
    }

    public int ReadExports(IReadOnlyList<string> files)
    {
        const int maxBatchBytes = 32 * 1024 * 1024;
        var found = new Dictionary<string, ImportedCodexLogin>(StringComparer.Ordinal);
        var remaining = maxBatchBytes;
        var skipped = 0;
        foreach (var path in files)
        {
            using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
            if (stream.Length > remaining) throw new InvalidDataException("Export batch too large.");
            remaining -= (int)stream.Length;
            using var doc = JsonDocument.Parse(stream);
            var root = doc.RootElement;
            if (root.ValueKind == JsonValueKind.Array)
            {
                foreach (var entry in root.EnumerateArray()) Add(entry);
            }
            else Add(root);
        }
        foreach (var login in found.Values)
        {
            var existing = _choices.GetValueOrDefault(login.AccountId);
            if (_candidates.TryGetValue(login.AccountId, out var earlier) && MoreRecent(earlier, login)) continue;
            _candidates[login.AccountId] = login;
            if (existing is not { AlreadyImported: true, CockpitLinked: true })
                _choices[login.AccountId] = Choice(login, existing?.AlreadyImported == true);
        }
        return skipped;

        void Add(JsonElement entry)
        {
            var login = ReadLogin(entry);
            if (login is null) { skipped++; return; }
            if (!found.TryGetValue(login.AccountId, out var previous) || !MoreRecent(previous, login))
                found[login.AccountId] = login;
        }
    }

    public bool HasChanges(IReadOnlySet<string> selected) =>
        _choices.Values.Any(row => row.AlreadyImported && !selected.Contains(row.AccountId))
        || _candidates.Values.Any(account => selected.Contains(account.AccountId)
            && _choices[account.AccountId] is var existing
            && (!existing.AlreadyImported || (!existing.CockpitLinked && !account.CockpitLinked)));

    public void Save(IEnumerable<string> selectedIds)
    {
        var selected = selectedIds.ToHashSet(StringComparer.Ordinal);
        if (selected.Count > ImportedCodexStore.Capacity || !selected.IsSubsetOf(_choices.Keys))
            throw new InvalidDataException("Invalid account selection.");
        if (!HasChanges(selected)) return;
        _store.SaveSelection(_choices.Values.Where(row => row.AlreadyImported && !selected.Contains(row.AccountId))
            .Select(row => row.AccountId), _candidates.Values.Where(row => selected.Contains(row.AccountId)));
    }

    private static bool MoreRecent(ImportedCodexLogin previous, ImportedCodexLogin next) =>
        previous.UpdatedAt is { } stamp && (next.UpdatedAt is null || stamp > next.UpdatedAt);

    private static CodexImportChoice Choice(ImportedCodexLogin account, bool existing)
    {
        var suffix = CodexQuotaService.StableCardKey(account.AccountId)[6..];
        var display = string.IsNullOrWhiteSpace(account.Email) ? $"Codex {suffix}"
            : $"{CodexAccountFormatting.MaskEmail(account.Email)} · {suffix}";
        return new(account.AccountId, account.Plan is { } plan ? $"{display} · {plan}" : display, existing)
        { CockpitLinked = account.CockpitLinked };
    }

    private static ImportedCodexLogin? ReadLogin(JsonElement row)
    {
        if (row.ValueKind != JsonValueKind.Object || row.StringProperty("type") is { } type && type != "codex" ||
            row.StringProperty("auth_mode") is "apikey" or "agentIdentity" ||
            row.StringProperty("OPENAI_API_KEY", "openai_api_key") is not null) return null;
        var tokens = row.ObjectProperty("tokens") ?? row;
        var access = tokens.StringProperty("access_token");
        var refresh = tokens.StringProperty("refresh_token");
        if (!ValidToken(access, 32768) || !ValidToken(refresh, 32768)) return null;
        var identity = tokens.StringProperty("id_token");
        var idClaim = CodexQuotaService.OpenAiAccountId(identity);
        var accessClaim = CodexQuotaService.OpenAiAccountId(access);
        if (idClaim is not null && accessClaim is not null && idClaim != accessClaim) return null;
        var claim = idClaim ?? accessClaim;
        var id = tokens.StringProperty("account_id") ?? row.StringProperty("account_id") ?? claim;
        if (!ValidToken(id, 256) || (claim is not null && !string.Equals(id, claim, StringComparison.Ordinal))) return null;
        var email = row.StringProperty("email") ?? CredentialSupport.JwtString(identity, "email")
            ?? CredentialSupport.JwtNestedString(access, "https://api.openai.com/profile", "email");
        var plan = CodexPlanNormalization.Normalize(row.StringProperty("plan_type")
            ?? CredentialSupport.JwtNestedString(identity, "https://api.openai.com/auth", "chatgpt_plan_type")
            ?? CredentialSupport.JwtNestedString(access, "https://api.openai.com/auth", "chatgpt_plan_type"));
        var client = CredentialSupport.JwtAudience(identity);
        if (client?.StartsWith("app_", StringComparison.Ordinal) != true)
            client = CredentialSupport.JwtString(access, "client_id", "azp") ?? row.StringProperty("client_id");
        var updated = DateTimeOffset.TryParse(row.StringProperty("last_refresh"), CultureInfo.InvariantCulture,
            DateTimeStyles.AssumeUniversal, out var stamp) && stamp <= DateTimeOffset.UtcNow.AddMinutes(5)
            ? stamp : (DateTimeOffset?)null;
        var material = Encoding.UTF8.GetBytes(access + "\0" + refresh);
        string fingerprint;
        try { fingerprint = Convert.ToHexString(SHA256.HashData(material)); }
        finally { CryptographicOperations.ZeroMemory(material); }
        return new(id!, ValidValue(email, 320) ? email : null, plan, access!, refresh!,
            ValidValue(client, 128) && client!.StartsWith("app_", StringComparison.Ordinal) ? client : CodexQuotaService.DefaultClientId,
            updated) { ExportFingerprint = fingerprint };
    }

    private static bool ValidValue(string? value, int length) =>
        !string.IsNullOrWhiteSpace(value) && value.Length <= length && !value.Any(char.IsControl);

    internal static bool ValidToken(string? value, int length) =>
        value is { Length: > 0 } && value.Length <= length && value.All(c => c is >= '!' and <= '~');
}
