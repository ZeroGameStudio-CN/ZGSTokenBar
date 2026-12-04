namespace ZGSTokenBar.Core;

internal readonly record struct ClaudeLogFile(string Path, long Length, long WriteTicks, ulong Id = 0, long Revision = 0);

internal sealed class ClaudeSessionCatalog : IDisposable
{
    private readonly HashSet<ulong> _directories = [];
    private readonly Dictionary<ulong, ClaudeLogFile> _files = [];
    private readonly HashSet<ulong> _openOrChanged = [];
    private readonly HashSet<ulong> _changed = [];
    private long _revision;
    private ClaudeChangeJournal? _journal;
    private string? _root;
    private ulong _rootId;
    private bool _ready;
    private long _retryAfter;
    private ClaudeLogFile[] _newest = [];
    internal bool Ready => _ready;
    internal int FileQueries { get; private set; }
    internal int DirectoriesVisited { get; private set; }

    internal IReadOnlyList<ClaudeLogFile>? Read(string root, int limit, CancellationToken token)
    {
        FileQueries = DirectoriesVisited = 0;
        if (!string.Equals(_root, root, StringComparison.OrdinalIgnoreCase))
        {
            Dispose();
            _root = root;
            _journal = ClaudeChangeJournal.Open(root);
        }
        if (_journal is null || Environment.TickCount64 < _retryAfter) return null;

        _changed.Clear();
        if (!_ready || !_journal.TryStat(root, true, out var rootId, out _, out _, out _)
            || rootId != _rootId || !_journal.Read(_directories, _changed))
            return RebuildOrPoll(root, limit, token);

        _ready = false; // Rebuild before reuse if cancellation interrupts the update.
        _openOrChanged.UnionWith(_changed);
        var rerank = false;
        foreach (var id in _openOrChanged.ToArray())
        {
            token.ThrowIfCancellationRequested();
            if (!_files.TryGetValue(id, out var old))
            {
                _openOrChanged.Remove(id);
                continue;
            }
            FileQueries++;
            if (!_journal.TryStat(old.Path, false, out var current, out var size, out var ticks, out var inUse)
                || id != current) return RebuildOrPoll(root, limit, token);
            if (!inUse) _openOrChanged.Remove(id);
            if (size == old.Length && ticks == old.WriteTicks && !_changed.Contains(id)) continue;
            _files[id] = new ClaudeLogFile(old.Path, size, ticks, id, ++_revision);
            rerank = true;
        }
        if (rerank) Rank(limit);
        _ready = true;
        return _newest;
    }

    private IReadOnlyList<ClaudeLogFile>? RebuildOrPoll(string root, int limit, CancellationToken token)
    {
        if (Rebuild(root, limit, token)) return _newest;
        // A locked subtree or an unavailable journal must not double the cost of every legacy poll.
        _retryAfter = Environment.TickCount64 + 60_000;
        return null;
    }

    private bool Rebuild(string root, int limit, CancellationToken token)
    {
        _ready = false;
        _directories.Clear();
        _files.Clear();
        _openOrChanged.Clear();
        if (!_journal!.Reset()) return false;
        try
        {
            // Enumerate files and subdirectories together. Do not follow junctions.
            var pending = new Stack<DirectoryInfo>();
            pending.Push(new DirectoryInfo(root));
            while (pending.TryPop(out var dir))
            {
                token.ThrowIfCancellationRequested();
                DirectoriesVisited++;
                if (!_journal.TryStat(dir.FullName, true, out var directoryId, out _, out _, out _)) return false;
                if (_directories.Count == 0) _rootId = directoryId;
                if (!_directories.Add(directoryId)) continue;
                foreach (var item in dir.EnumerateFileSystemInfos())
                {
                    token.ThrowIfCancellationRequested();
                    if (item is DirectoryInfo child)
                    {
                        if ((child.Attributes & FileAttributes.ReparsePoint) == 0) pending.Push(child);
                        continue;
                    }
                    if (!item.Extension.Equals(".jsonl", StringComparison.OrdinalIgnoreCase)
                        || Path.GetFileNameWithoutExtension(item.Name.AsSpan()).Trim().IsEmpty) continue;
                    if ((item.Attributes & FileAttributes.ReparsePoint) != 0) return false;
                    FileQueries++;
                    if (!_journal.TryStat(item.FullName, false, out var id, out var size, out var ticks, out var inUse)
                        || !_files.TryAdd(id, new ClaudeLogFile(item.FullName, size, ticks, id, ++_revision))) return false;
                    if (inUse) _openOrChanged.Add(id);
                }
            }
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException) { return false; }
        Rank(limit);
        _ready = true;
        return true;
    }

    private void Rank(int limit) => _newest = _files.Values.Where(f => f.Length > 0)
        .OrderByDescending(f => f.WriteTicks).Take(limit).ToArray();

    public void Dispose()
    {
        _journal?.Dispose();
        _journal = null;
        _retryAfter = 0;
        _root = null;
        _ready = false;
        _directories.Clear();
        _files.Clear();
        _openOrChanged.Clear();
        _newest = [];
    }

}
