namespace ZGSTokenBar.Core;

public sealed record AiGatewayConnection(string Endpoint, string Token);

public interface IAiGatewayConnectionStore
{
    AiGatewayConnection? Read();
    void Write(AiGatewayConnection connection);
    void Delete();
}

public static class AiGatewayEndpoint
{
    public static bool TryNormalize(string? value, out string endpoint) => ObserverEndpoint.TryNormalize(value, out endpoint);

    public static string Mask(string endpoint) => ObserverEndpoint.Mask(endpoint);
}

public sealed class AiGatewayConnectionStore : IAiGatewayConnectionStore
{
    public const string TargetName = "ZGSTokenBar:ai-gateway-balance";
    private static readonly ObserverCredentialStore Credentials = new(TargetName, "AI Gateway", "gateway");

    public AiGatewayConnection? Read() => Credentials.Read() is { } value
        ? new AiGatewayConnection(value.Endpoint, value.Token)
        : null;

    public void Write(AiGatewayConnection connection) => Credentials.Write(connection.Endpoint, connection.Token);

    public void Delete() => Credentials.Delete();
}
