namespace Reframe.Shell.Core;

/// <summary>
/// What the Stages panes show, read once for all windows (R9.4): every repository at most every 5 minutes, at most
/// <see cref="StageBoard.MaxConcurrency"/> at a time, and none begun while no pane is on screen. A read that has begun is
/// finished. Used on one thread (the windows'); only the scan and the reads themselves run elsewhere.
/// </summary>
public sealed class StageReads
{
    /// <summary>The one the windows share.</summary>
    public static readonly StageReads Shared = new();

    sealed class Entry
    {
        /// <summary>When its last read began, finished or not: the next one waits 5 minutes from here.</summary>
        public DateTimeOffset? Started;
        /// <summary>When the last finished read began, whatever came of it.</summary>
        public DateTimeOffset? Attempted;
        public bool Reading;
        public Task Read = Task.CompletedTask;
        public StageRepoSnapshot? Snapshot;
    }

    readonly Dictionary<string, Entry> entries = new(StringComparer.OrdinalIgnoreCase);
    readonly List<Func<bool>> viewers = [];
    readonly CancellationTokenSource ended = new();
    IReadOnlyDictionary<string, string> owners = new Dictionary<string, string>();
    bool scanning;

    public Func<DateTimeOffset> Now { get; set; } = () => DateTimeOffset.Now;
    public Func<string, IReadOnlyDictionary<string, string>, CancellationToken, Task<StageRepoResult>> Fetch { get; set; } = StageBoard.ReadRepositoryAsync;

    /// <summary>The tracked repositories; null until the records were looked at.</summary>
    public IReadOnlyList<string>? Repositories { get; private set; }

    /// <summary>A read began (false), or what there is to show changed (true).</summary>
    public event Action<bool>? Changed;

    IEnumerable<Entry> Tracked => (Repositories ?? []).Select(EntryOf);

    public IReadOnlyList<StageRepoSnapshot> Snapshots => [.. Tracked.Select(e => e.Snapshot).OfType<StageRepoSnapshot>()];
    public bool Reading => Tracked.Any(e => e.Reading);
    /// <summary>The oldest of the repositories' last reads: nothing shown without an error is older.</summary>
    public DateTimeOffset? LastAttemptAt => Tracked.Min(e => e.Attempted);
    public bool AllFailed => Repositories is { Count: > 0 } && Tracked.All(e => e.Snapshot?.Error is not null);
    /// <summary>When the first of the repositories may be read again; null when one may be now.</summary>
    public DateTimeOffset? NextAt =>
        Repositories is not { Count: > 0 } || Tracked.Any(Due) ? null : StageBoard.NextRefreshAt(Tracked.Min(e => e.Started));

    /// <summary>Adds a pane by its answer to "are you on screen?".</summary>
    public void Add(Func<bool> onScreen) => viewers.Add(onScreen);
    public void Remove(Func<bool> onScreen) => viewers.Remove(onScreen);

    /// <summary>Looks at the records again and reads the repositories that are due; done when no read runs.</summary>
    public async Task RefreshAsync(string stagesDir)
    {
        if (scanning) return;
        scanning = true;
        try
        {
            var records = await Task.Run(() => StageBoard.ScanRecords(stagesDir));
            owners = records.Owners;
            var same = Repositories is { } before && before.SequenceEqual(records.Repositories);
            Repositories = records.Repositories;
            if (!same) Changed?.Invoke(true);
        }
        finally
        {
            scanning = false;
        }
        ReadDue();
        while (Reading) await Task.WhenAll(Tracked.Where(e => e.Reading).Select(e => e.Read));
    }

    /// <summary>The process ends: no read is begun any more, and the running ones' gh is stopped before this returns.</summary>
    public void End() => ended.Cancel();

    /// <summary>Shows <paramref name="snapshots"/> as read at <paramref name="attemptAt"/> (the visual capture).</summary>
    public void Show(IReadOnlyList<StageRepoSnapshot> snapshots, DateTimeOffset attemptAt)
    {
        Repositories = [.. snapshots.Select(s => s.Repo)];
        foreach (var snapshot in snapshots)
        {
            var entry = EntryOf(snapshot.Repo);
            (entry.Started, entry.Attempted, entry.Snapshot) = (attemptAt, attemptAt, snapshot);
        }
        Changed?.Invoke(true);
    }

    Entry EntryOf(string repo)
    {
        if (!entries.TryGetValue(repo, out var entry)) entries[repo] = entry = new Entry();
        return entry;
    }

    bool Due(Entry entry) => !entry.Reading && StageBoard.CanRefresh(entry.Started, Now());

    void ReadDue()
    {
        foreach (var repo in Repositories ?? [])
        {
            if (ended.IsCancellationRequested || entries.Values.Count(e => e.Reading) >= StageBoard.MaxConcurrency || !viewers.Any(v => v())) return;
            var entry = EntryOf(repo);
            if (!Due(entry)) continue;
            entry.Started = Now();
            entry.Reading = true;
            entry.Read = ReadAsync(repo, entry, entry.Started.Value);
        }
    }

    async Task ReadAsync(string repo, Entry entry, DateTimeOffset at)
    {
        Changed?.Invoke(false);
        StageRepoResult result;
        try
        {
            var (fetch, tracked) = (Fetch, owners);
            result = await Task.Run(() => fetch(repo, tracked, ended.Token), ended.Token);
        }
        catch (OperationCanceledException) when (ended.IsCancellationRequested)
        {
            entry.Reading = false;
            return;
        }
        catch (Exception e)
        {
            result = new StageRepoResult(null, StageBoard.FirstLine(e.Message));
        }
        entry.Attempted = at;
        entry.Snapshot = result is { Error: null, Data: { } data }
            ? new StageRepoSnapshot(repo, data, at, null)
            : new StageRepoSnapshot(repo, entry.Snapshot?.Data, entry.Snapshot?.ReadAt, result.Error ?? "Could not read repository");
        entry.Reading = false;
        Changed?.Invoke(true);
        ReadDue();
    }
}
