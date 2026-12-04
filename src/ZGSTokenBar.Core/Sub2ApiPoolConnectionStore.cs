namespace ZGSTokenBar.Core;

public sealed record Sub2ApiPoolConnection(string Endpoint, string Token);

public interface ISub2ApiPoolConnectionStore
{
    Sub2ApiPoolConnection? Read();
    void Write(Sub2ApiPoolConnection connection);
    void Delete();
}

public static class Sub2ApiPoolEndpoint
{
    public static bool TryNormalize(string? value, out string endpoint) => ObserverEndpoint.TryNormalize(value, out endpoint);

    public static string Mask(string endpoint) => ObserverEndpoint.Mask(endpoint);
}

public sealed class Sub2ApiPoolConnectionStore : ISub2ApiPoolConnectionStore
{
    public const string TargetName = "ZGSTokenBar:sub2api-pool";
    private static readonly ObserverCredentialStore Credentials = new(TargetName, "Sub2API pool", "observer");

    public Sub2ApiPoolConnection? Read() => Credentials.Read() is { } value
        ? new Sub2ApiPoolConnection(value.Endpoint, value.Token)
        : null;

    public void Write(Sub2ApiPoolConnection connection) => Credentials.Write(connection.Endpoint, connection.Token);

    public void Delete() => Credentials.Delete();
}
