namespace ZGSTokenBar;

/// <summary>Private test data shared by CLI acceptance and the packaged plugin handshake.</summary>
internal sealed class AcceptanceDirectory
{
    internal string Root { get; }

    internal AcceptanceDirectory(string scope)
    {
        Root = Path.Combine(Path.GetTempPath(), $"zgstokenbar-{scope}-{Guid.NewGuid():N}");
        Directory.CreateDirectory(Root);
    }

    internal async Task RemoveAsync()
    {
        // Windows can retain a transient image lock after the child exits.
        // Retry cleanup only. A persistent lock still fails acceptance.
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                Directory.Delete(Root, recursive: true);
                return;
            }
            catch (DirectoryNotFoundException) when (!Directory.Exists(Root)) { return; }
            catch (Exception ex) when (attempt < 24 && ex is IOException or UnauthorizedAccessException)
            {
                await Task.Delay(100).ConfigureAwait(false);
            }
        }
    }
}
