using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Fork a thread at a point of its conversation (the Chat view's "Fork from here"): the transcript up to that point
/// becomes the transcript of a new thread, which is resumed next to the old one. A thread stuck on a rejection can be
/// continued from before it, with another approach. The old transcript is only read.</summary>
sealed partial class ShellController
{
    /// <summary>The new thread's id, or null when there was no fork.</summary>
    public async Task<string?> ForkSessionAsync(string windowId, string sessionId, string uuid, bool before)
    {
        if (!Writable || Fixture is not null || !State.Sessions.TryGetValue(sessionId, out var record)) return null;
        var source = FindTranscript(record.ClaudeSessionId);
        if (source is null || !windows.TryGetValue(windowId, out var window))
        {
            SetStatus(Status + " (fork: the conversation was not found)");
            return null;
        }
        var newId = Guid.NewGuid().ToString();
        var made = Path.Combine(Path.GetDirectoryName(source)!, newId + ".jsonl");
        TranscriptFork.Made? cut;
        var (mine, files) = ("", (IReadOnlyList<string>)[]);
        try
        {
            (cut, (mine, files)) = await Task.Run(() =>
            {
                TranscriptFork.Made? Cut(Func<Stream> open)
                {
                    using var output = new FileStream(made, FileMode.Create, FileAccess.Write, FileShare.Read, 1 << 16);
                    return TranscriptFork.Write(open, uuid, before, record.ClaudeSessionId, newId, output);
                }
                var done = Cut(() => new FileStream(source, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete));
                // From before the last compaction: those lines are in the history beside it, which can be large.
                if (done is not { Speaks: true } && File.Exists(TranscriptHistory.FileOf(source))) done = Cut(() => TranscriptHistory.Open(source));
                if (done is not { Speaks: true }) File.Delete(made);
                return (done, before && done is not null ? TranscriptFork.Again(done.Message, p => Drops.Save("picture" + p.Ending, Convert.FromBase64String(p.Data!))) : ("", []));
            });
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or FormatException)
        {
            Log($"fork failed: {e.Message}");
            SetStatus(Status + " (fork: it could not be written)");
            try { File.Delete(made); }
            catch (Exception left) when (left is IOException or UnauthorizedAccessException) { Log($"fork: {left.Message}"); }
            return null;
        }
        // Before the first message there is nothing to resume: a new thread, with that message in its box.
        var fresh = cut is { Speaks: false } && mine.Length > 0;
        if (cut is null || !cut.Speaks && !fresh)
        {
            SetStatus(Status + " (fork: nothing to continue from there)");
            return null;
        }
        var copy = new SessionRecord
        {
            Id = Guid.NewGuid().ToString(),
            ClaudeSessionId = newId,
            Cwd = record.Cwd,
            Name = (record.Name ?? "thread") + " (fork)",
            Used = !fresh,
            CreatedAt = Now(),
            LastActiveAt = Now(),
            Launch = new LaunchOptions
            {
                Provider = record.Launch.Provider, Model = record.Launch.Model, Effort = record.Launch.Effort,
                PermissionMode = record.Launch.PermissionMode, AddDirs = record.Launch.AddDirs,
            },
        };
        State.Sessions[copy.Id] = copy;
        if (mine.Length > 0)
        {
            Drafts.Put(copy.Id, mine, mine: true);
            Drafts.Added(copy.Id, files);
        }
        window.PlaceSession(copy.Id, null);
        Saved();
        Log($"fork: {sessionId} at {uuid} ({(before ? "before" : "after")}) -> {copy.Id}");
        await StartOrTakeOverAsync(copy.Id, fresh ? "new" : "resume", windowId);
        return copy.Id;
    }
}
