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
        List<string>? cut;
        string mine;
        try
        {
            (cut, mine) = await Task.Run(() =>
            {
                static List<string> Lines(Stream stream)
                {
                    using var reader = new StreamReader(stream);
                    List<string> lines = [];
                    while (reader.ReadLine() is { } line) lines.Add(line);
                    return lines;
                }
                var lines = Lines(new FileStream(source, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete));
                var kept = TranscriptFork.Cut(lines, uuid, before, record.ClaudeSessionId, newId);
                // From before the last compaction: those lines are in the history beside it, which can be large.
                if ((kept is null || !TranscriptFork.Speaks(kept)) && File.Exists(TranscriptHistory.FileOf(source)))
                {
                    lines = Lines(TranscriptHistory.Open(source));
                    kept = TranscriptFork.Cut(lines, uuid, before, record.ClaudeSessionId, newId);
                }
                return (kept, before ? TranscriptFork.TextOf(lines, uuid) : "");
            });
            if (cut is not null && !TranscriptFork.Speaks(cut)) cut = [];
            if (cut is { Count: > 0 })
                await File.WriteAllLinesAsync(Path.Combine(Path.GetDirectoryName(source)!, newId + ".jsonl"), cut);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Log($"fork failed: {e.Message}");
            return null;
        }
        // Before the first message there is nothing to resume: a new thread, with that message in its box.
        var fresh = cut is { Count: 0 } && mine.Length > 0;
        if (cut is null || cut.Count == 0 && !fresh)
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
        if (mine.Length > 0) Drafts.Put(copy.Id, mine);
        window.PlaceSession(copy.Id, null);
        Saved();
        Log($"fork: {sessionId} at {uuid} ({(before ? "before" : "after")}) -> {copy.Id}");
        await StartOrTakeOverAsync(copy.Id, fresh ? "new" : "resume", windowId);
        return copy.Id;
    }
}
