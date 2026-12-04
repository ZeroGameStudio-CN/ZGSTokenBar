using System.Net;
using System.Net.Http.Headers;
using System.Text.Json;

namespace ZGSTokenBar.Core;

internal sealed class Sub2ApiObserverClient(HttpClient httpClient, ISub2ApiPoolConnectionStore? connectionStore)
{
    private readonly ISub2ApiPoolConnectionStore _connections = connectionStore ?? new Sub2ApiPoolConnectionStore();

    internal async Task<TResult> GetAsync<TResult>(
        string path,
        DateTimeOffset now,
        Func<byte[], DateTimeOffset, TResult> parse,
        Func<ProviderHealthCode, TResult> failure,
        CancellationToken cancellationToken)
    {
        Sub2ApiPoolConnection? connection;
        try
        {
            connection = _connections.Read();
        }
        catch
        {
            return failure(ProviderHealthCode.MissingCredentials);
        }

        if (connection is null) return failure(ProviderHealthCode.MissingCredentials);
        if (!Sub2ApiPoolEndpoint.TryNormalize(connection.Endpoint, out var endpoint))
        {
            return failure(ProviderHealthCode.EndpointBlocked);
        }

        using var request = new HttpRequestMessage(HttpMethod.Get, endpoint + path);
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", connection.Token);
        try
        {
            using var response = await httpClient.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken);
            if (!response.IsSuccessStatusCode)
            {
                return failure(response.StatusCode == HttpStatusCode.RequestTimeout
                    ? ProviderHealthCode.Timeout
                    : ProviderHealthCode.HttpError);
            }
            return parse(await BoundedHttpBodyReader.ReadAsync(response, cancellationToken), now);
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            return failure(ProviderHealthCode.Timeout);
        }
        catch (HttpRequestException)
        {
            return failure(ProviderHealthCode.Unavailable);
        }
        catch (Exception error) when (error is InvalidDataException or JsonException)
        {
            return failure(ProviderHealthCode.HttpError);
        }
    }
}
