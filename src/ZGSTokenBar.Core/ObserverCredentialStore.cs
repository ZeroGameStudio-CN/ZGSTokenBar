using System.Runtime.InteropServices;
using System.Text.Json;

namespace ZGSTokenBar.Core;

internal static class ObserverEndpoint
{
    public static bool TryNormalize(string? value, out string endpoint)
    {
        endpoint = string.Empty;
        if (string.IsNullOrWhiteSpace(value)
            || !Uri.TryCreate(value.Trim(), UriKind.Absolute, out var uri)
            || uri.UserInfo.Length > 0
            || uri.Query.Length > 0
            || uri.Fragment.Length > 0
            || uri.AbsolutePath is not ("" or "/")
            || uri.Host.Length == 0)
        {
            return false;
        }

        var isHttps = uri.Scheme.Equals(Uri.UriSchemeHttps, StringComparison.OrdinalIgnoreCase);
        var isHttp = uri.Scheme.Equals(Uri.UriSchemeHttp, StringComparison.OrdinalIgnoreCase);
        var isLoopback = uri.IsLoopback
            || uri.Host.Equals("localhost", StringComparison.OrdinalIgnoreCase);
        if (!isHttps && !(isHttp && isLoopback)) return false;

        var builder = new UriBuilder(uri)
        {
            Path = string.Empty,
            Query = string.Empty,
            Fragment = string.Empty,
        };
        endpoint = builder.Uri.GetLeftPart(UriPartial.Authority).TrimEnd('/');
        return true;
    }

    public static string Mask(string endpoint)
    {
        return Uri.TryCreate(endpoint, UriKind.Absolute, out var uri)
            ? uri.GetLeftPart(UriPartial.Authority)
            : "(invalid endpoint)";
    }
}

internal sealed class ObserverCredentialStore(string targetName, string service, string endpointLabel)
{
    private const uint CredentialTypeGeneric = 1;
    private const uint CredentialPersistLocalMachine = 2;
    private const int ErrorNotFound = 1168;

    internal (string Endpoint, string Token)? Read()
    {
        if (!OperatingSystem.IsWindows()) return null;
        if (!CredRead(targetName, CredentialTypeGeneric, 0, out var credentialPointer))
        {
            _ = Marshal.GetLastWin32Error();
            return null;
        }

        try
        {
            var native = Marshal.PtrToStructure<NativeCredential>(credentialPointer);
            if (native.CredentialBlob == nint.Zero || native.CredentialBlobSize is 0 or > 64 * 1024)
            {
                return null;
            }

            var bytes = new byte[checked((int)native.CredentialBlobSize)];
            Marshal.Copy(native.CredentialBlob, bytes, 0, bytes.Length);
            return Decode(bytes);
        }
        finally
        {
            CredFree(credentialPointer);
        }
    }

    internal static (string Endpoint, string Token)? Decode(ReadOnlyMemory<byte> bytes)
    {
        try
        {
            using var document = JsonDocument.Parse(bytes);
            var root = document.RootElement;
            if (!root.TryGetProperty("version", out var version)
                || version.ValueKind != JsonValueKind.Number
                || version.GetInt32() != 1
                || !root.TryGetProperty("endpoint", out var endpointValue)
                || endpointValue.ValueKind != JsonValueKind.String
                || !ObserverEndpoint.TryNormalize(endpointValue.GetString(), out var endpoint)
                || !root.TryGetProperty("token", out var tokenValue)
                || tokenValue.ValueKind != JsonValueKind.String)
            {
                return null;
            }

            var token = tokenValue.GetString();
            if (string.IsNullOrWhiteSpace(token)
                || token.Length > 4096
                || token.Contains('\r')
                || token.Contains('\n'))
            {
                return null;
            }

            return (endpoint, token);
        }
        catch (JsonException)
        {
            return null;
        }
    }

    internal void Write(string endpointValue, string token)
    {
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException($"{service} credentials require Windows Credential Manager.");
        if (!ObserverEndpoint.TryNormalize(endpointValue, out var endpoint))
        {
            throw new ArgumentException($"The {endpointLabel} endpoint must use HTTPS, except for loopback development.", "connection");
        }
        if (string.IsNullOrWhiteSpace(token)
            || token.Length > 4096
            || token.Contains('\r')
            || token.Contains('\n'))
        {
            throw new ArgumentException($"The {service} observer token is invalid.", "connection");
        }

        var payload = Encode(endpoint, token);
        var target = Marshal.StringToCoTaskMemUni(targetName);
        var username = Marshal.StringToCoTaskMemUni("ZGSTokenBar");
        var blob = Marshal.AllocCoTaskMem(payload.Length);
        try
        {
            Marshal.Copy(payload, 0, blob, payload.Length);
            var native = new NativeCredential
            {
                Type = CredentialTypeGeneric,
                TargetName = target,
                CredentialBlob = blob,
                CredentialBlobSize = (uint)payload.Length,
                Persist = CredentialPersistLocalMachine,
                UserName = username,
            };
            if (!CredWrite(ref native, 0))
            {
                throw new InvalidOperationException($"Windows Credential Manager write failed ({Marshal.GetLastWin32Error()}).");
            }
        }
        finally
        {
            Marshal.FreeCoTaskMem(target);
            Marshal.FreeCoTaskMem(username);
            Marshal.FreeCoTaskMem(blob);
        }
    }

    internal static byte[] Encode(string endpoint, string token)
    {
        using var payloadStream = new MemoryStream();
        using (var writer = new Utf8JsonWriter(payloadStream))
        {
            writer.WriteStartObject();
            writer.WriteNumber("version", 1);
            writer.WriteString("endpoint", endpoint);
            writer.WriteString("token", token);
            writer.WriteEndObject();
        }
        return payloadStream.ToArray();
    }

    internal void Delete()
    {
        if (!OperatingSystem.IsWindows()) return;
        if (!CredDelete(targetName, CredentialTypeGeneric, 0))
        {
            var error = Marshal.GetLastWin32Error();
            if (error != ErrorNotFound) throw new InvalidOperationException($"Windows Credential Manager delete failed ({error}).");
        }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct NativeCredential
    {
        public uint Flags;
        public uint Type;
        public nint TargetName;
        public nint Comment;
        public long LastWritten;
        public uint CredentialBlobSize;
        public nint CredentialBlob;
        public uint Persist;
        public uint AttributeCount;
        public nint Attributes;
        public nint TargetAlias;
        public nint UserName;
    }

    [DllImport("Advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CredRead(string target, uint type, uint reservedFlag, out nint credential);

    [DllImport("Advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CredWrite(ref NativeCredential userCredential, uint flags);

    [DllImport("Advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CredDelete(string target, uint type, uint flags);

    [DllImport("Advapi32.dll", SetLastError = true)]
    private static extern bool CredFree(nint buffer);
}
