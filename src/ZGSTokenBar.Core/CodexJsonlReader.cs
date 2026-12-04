namespace ZGSTokenBar.Core;

internal static class CodexJsonlReader
{
    internal const int MaximumLineBytes = 256 * 1024;
    private const int BufferSize = 64 * 1024;

    internal readonly record struct ScanResult(long BytesRead, long LastCompleteOffset, int ParsedLines, int OversizedLines);

    // The span is valid for this call. Return false to finish on the current record.
    internal delegate bool VisitLine(ReadOnlySpan<byte> utf8);

    internal static FileStream Open(string path) =>
        new(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, BufferSize, FileOptions.SequentialScan);

    internal static ScanResult ReadRange(string path, long start, long end, bool discardFirst, bool includeFinal,
        VisitLine visit, CancellationToken cancellationToken)
    {
        using var stream = Open(path);
        end = Math.Min(end, stream.Length);
        stream.Position = Math.Clamp(start, 0, end);
        return Read(stream, end - stream.Position, discardFirst, includeFinal, visit, cancellationToken);
    }

    internal static ScanResult Read(FileStream stream, long byteLimit, bool discardFirst, bool includeFinal,
        VisitLine visit, CancellationToken cancellationToken)
    {
        var start = stream.Position;
        var lastCompleteOffset = start;
        var block = new byte[BufferSize];
        using var line = new MemoryStream(BufferSize);
        long bytesRead = 0;
        var oversized = false;
        var parsedLines = 0;
        var oversizedLines = 0;

        while (bytesRead < byteLimit)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var count = stream.Read(block, 0, (int)Math.Min(block.Length, byteLimit - bytesRead));
            if (count == 0) break;
            var blockStart = start + bytesRead;
            bytesRead += count;
            var offset = 0;
            while (offset < count)
            {
                var remaining = block.AsSpan(offset, count - offset);
                var newline = remaining.IndexOf((byte)'\n');
                var piece = newline < 0 ? remaining : remaining[..newline];
                if (!discardFirst && !oversized)
                {
                    oversized = line.Length + piece.Length > MaximumLineBytes;
                    if (!oversized) line.Write(piece);
                }
                if (newline < 0) break;

                offset += newline + 1;
                lastCompleteOffset = blockStart + offset;
                if (!discardFirst && !EmitLine())
                    return new(bytesRead, lastCompleteOffset, parsedLines, oversizedLines);
                discardFirst = false;
                oversized = false;
                line.SetLength(0);
            }
        }

        if (includeFinal && !discardFirst) EmitLine();
        return new(bytesRead, lastCompleteOffset, parsedLines, oversizedLines);

        bool EmitLine()
        {
            if (oversized) oversizedLines++;
            else if (line.Length > 0)
            {
                parsedLines++;
                var utf8 = line.GetBuffer().AsSpan(0, (int)line.Length);
                return visit(utf8[^1] == (byte)'\r' ? utf8[..^1] : utf8);
            }
            return true;
        }
    }
}
