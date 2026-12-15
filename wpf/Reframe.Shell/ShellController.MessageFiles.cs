using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A long message's file (<see cref="LongMessages"/>) is marked handled once the thread it was typed into has
/// worked on it and stopped (still so <see cref="ReportGrace"/> later: a queued message a busy thread takes right after
/// a stop is not marked before it is read). Read again later, after a compaction or by another thread browsing the
/// shared folder, the file says it was delivered and is not a new request. Kept in memory only: a reload leaves the
/// pending files unmarked (they still name their recipient).</summary>
sealed partial class ShellController
{
    sealed class DeliveredFile(string path, DateTimeOffset at)
    {
        public string Path { get; } = path;
        public DateTimeOffset At { get; } = at;
        public bool SeenBusy;
    }

    sealed class DeliveredFiles
    {
        public List<DeliveredFile> Files { get; } = [];
        public int Stops;
    }

    /// <summary>Thread id → the message files typed into it and not yet marked.</summary>
    readonly Dictionary<string, DeliveredFiles> deliveredFiles = [];

    void MessageFileDelivered(string sessionId, string? file)
    {
        if (file is null) return;
        if (!deliveredFiles.TryGetValue(sessionId, out var pending)) deliveredFiles[sessionId] = pending = new DeliveredFiles();
        // Typed in, it usually made the thread busy already (the hook comes while the typing finishes).
        pending.Files.Add(new DeliveredFile(file, DateTimeOffset.Now) { SeenBusy = StatusOf(sessionId) is "busy" or "background" });
    }

    void MessageFilesStatusChanged(string sessionId)
    {
        if (!deliveredFiles.TryGetValue(sessionId, out var pending)) return;
        var status = Runs(sessionId) ? StatusOf(sessionId) : "ended";
        if (status is "busy" or "background")
        {
            pending.Stops++;
            foreach (var f in pending.Files) f.SeenBusy = true;
        }
        else if (Stopped(status)) _ = MarkHandledAsync(sessionId, pending, ++pending.Stops);
    }

    async Task MarkHandledAsync(string sessionId, DeliveredFiles pending, int stop)
    {
        var finishedAt = DateTimeOffset.Now;
        await Task.Delay(ReportGrace);
        // The same stop (not busy again since), still stopped.
        if (!deliveredFiles.TryGetValue(sessionId, out var now) || now != pending || pending.Stops != stop) return;
        var status = Runs(sessionId) ? StatusOf(sessionId) : "ended";
        if (!Stopped(status)) return;
        var label = State.Sessions.TryGetValue(sessionId, out var record) ? StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd) : null;
        // A file not yet worked on waits for the turn it starts; an ended (or deleted) thread's are dropped unmarked.
        foreach (var f in pending.Files.Where(f => f.SeenBusy || status == "ended" || label is null).ToList())
        {
            pending.Files.Remove(f);
            // Gone: read with read_message, which removes it.
            if (f.SeenBusy && label is not null && System.IO.File.Exists(f.Path) && !LongMessages.MarkHandled(f.Path, label, f.At, finishedAt))
                TaskLog($"{sessionId}: the message file {f.Path} could not be marked handled");
        }
        if (pending.Files.Count == 0) deliveredFiles.Remove(sessionId);
    }
}
