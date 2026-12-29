using System.Diagnostics;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Thread names between Reframe and the CLIs: a rename made here is told to Claude Code with /rename, and a
/// /rename typed in a thread's CLI (Claude Code or agy) renames the thread here.</summary>
sealed partial class ShellController
{
    readonly HashSet<string> renaming = [];

    /// <summary>Tells each running, idle Claude Code renamed here its new name with /rename (a busy one at a later
    /// tick; one not running gets it with --name at its next start).</summary>
    public void SyncNames()
    {
        if (Quitting || Connection is not { IsOpen: true, IsObserver: false }) return;
        foreach (var record in State.Sessions.Values.ToList())
            // agy is not told names (its /rename is adopted, see AdoptGeminiRenameAsync): a Gemini thread's name here is Reframe's.
            if (record.Launch.Provider != "gemini" && ShellActions.NameToSync(record) is { } name && !renaming.Contains(record.Id) && Runs(record.Id) && StatusOf(record.Id) == "idle")
                _ = RenameRunningAsync(record, name);
    }

    /// <summary>How long after the user sent something in a thread its transcript is checked for a /rename: an Enter held
    /// while Reframe typed a message, or a title written late, is still seen. The reads are incremental.</summary>
    static readonly TimeSpan RenameWatch = TimeSpan.FromSeconds(60);

    readonly HashSet<string> readingTitles = [];

    /// <summary>The name Claude Code had when Reframe last typed /rename into each thread, the name typed, when, and the
    /// transcript's size just before: it may still end with the old title for a moment, so that title is not adopted for
    /// <see cref="RenameSettle"/> unless it was written after that size (the user renamed it back in the CLI).</summary>
    readonly Dictionary<string, (string? Old, string New, DateTimeOffset At, long? Size)> toldName = [];

    static readonly TimeSpan RenameSettle = TimeSpan.FromSeconds(30);

    /// <summary>A /rename the user typed in a thread's CLI renames the thread here too: the threads the user sent something
    /// in within <see cref="RenameWatch"/> are checked for a new custom title in their transcript (Claude and ChatGPT) or
    /// for a /rename in agy's input history (Gemini). Not while a rename made here is still to be told to the CLI or
    /// being typed: that one wins.</summary>
    void AdoptRenames(DateTimeOffset now)
    {
        var sent = InputGuard.SentSince(now - RenameWatch);
        if (sent.Count == 0 || Fixture is not null || !Writable || Services is not { } services) return;
        foreach (var id in sent)
            if (State.Sessions.TryGetValue(id, out var gemini) && gemini.Launch.Provider == "gemini")
            {
                if (gemini.ClaudeSessionId is { Length: > 0 } && !readingTitles.Contains(id)) _ = AdoptGeminiRenameAsync(gemini, now - RenameWatch);
            }
            else if (State.Sessions.TryGetValue(id, out var record)
                && record.ClaudeSessionId is { Length: > 0 } && WslPaths.Parse(record.Cwd, WslShare) is null
                && !readingTitles.Contains(id) && !renaming.Contains(id) && ShellActions.NameToSync(record) is null)
                _ = AdoptRenameAsync(services, record);
    }

    async Task AdoptRenameAsync(HostServices services, SessionRecord record)
    {
        readingTitles.Add(record.Id);
        try
        {
            var asked = ShellActions.NamesOf(record);
            var conversation = record.ClaudeSessionId!;
            var read = await services.CustomTitleAsync(ClaudeRegistry.Home(), conversation);
            var title = ShellActions.TitleName(read.Title);
            // Read after the title: Claude Code writes the title first.
            var entry = HostSessions.TryGetValue(record.Id, out var running) && running.Pid != 0
                ? await Task.Run(() => ClaudeRegistry.Entry(ClaudeRegistry.Home(), running.Pid)) : null;
            if (title is null || record.ClaudeSessionId != conversation || renaming.Contains(record.Id)
                || !State.Sessions.ContainsKey(record.Id)) return;
            if (toldName.TryGetValue(record.Id, out var told))
            {
                // The CLI has the new name, or this title was written after the rename: it is the user's.
                if (title == told.New || told.Size is { } size && read.ChangedAfter >= size || DateTimeOffset.Now - told.At >= RenameSettle)
                    toldName.Remove(record.Id);
                else if (title == told.Old)
                    return;
            }
            var label = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
            var others = State.Sessions.Values.Where(r => r.Id != record.Id && Runs(r.Id)).SelectMany(r => new[] { r.Name, r.ClaudeName });
            if (ShellActions.MadeUpByClaude(entry, conversation, read.Title, others)) return;
            if (NameTaken(record, title, "its CLI") || !ShellActions.AdoptClaudeTitle(record, read.Title, asked)) return;
            NameAdopted(record, label, "its CLI");
        }
        catch (HostServiceException e)
        {
            Trace.WriteLine($"rename: {record.Id} title not read: {e.Message}");
        }
        finally
        {
            readingTitles.Remove(record.Id);
        }
    }

    /// <summary>The time of the last agy /rename adopted for each Gemini thread: each one is taken once.</summary>
    readonly Dictionary<string, DateTimeOffset> agyRenamed = [];

    /// <summary>A Gemini thread renamed with agy's /rename: the name typed becomes the thread's, when it was typed since
    /// <paramref name="since"/> (an older one is not reapplied over a rename made here since). agy's own automatic titles
    /// are not renames and are left alone, and agy is never told a name: a Gemini thread's ClaudeName is not used.</summary>
    async Task AdoptGeminiRenameAsync(SessionRecord record, DateTimeOffset since)
    {
        readingTitles.Add(record.Id);
        try
        {
            var conversation = record.ClaudeSessionId!;
            var renamed = await Task.Run(() => Antigravity.LastRename(conversation));
            if (renamed is not { } rename || rename.At < since || agyRenamed.TryGetValue(record.Id, out var last) && rename.At <= last
                || record.ClaudeSessionId != conversation || !State.Sessions.ContainsKey(record.Id)) return;
            agyRenamed[record.Id] = rename.At;
            var label = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
            if (ShellActions.TitleName(rename.Title) is not { } title || record.Name == title || NameTaken(record, title, "agy")) return;
            record.Name = title;
            NameAdopted(record, label, "agy");
        }
        finally
        {
            readingTitles.Remove(record.Id);
        }
    }

    /// <summary>A name a running thread already has is not adopted (an automatic label, the folder's name, is not a name
    /// another thread is addressed by yet: checked too).</summary>
    bool NameTaken(SessionRecord record, string title, string where)
    {
        if (!ThreadsNamed(record.Id, title).Any(r => Runs(r.Id))) return false;
        Trace.WriteLine($"rename: {record.Id} renamed \"{title}\" in {where}, not adopted: a running thread has that name");
        return true;
    }

    void NameAdopted(SessionRecord record, string label, string where)
    {
        SaveSoon();
        NameChanged(record.Id);
        TakenOver(record.Id, $"it was renamed in {where}");
        Trace.WriteLine($"rename: {record.Id} renamed in {where}, from \"{label}\" to \"{record.Name}\"");
    }

    async Task RenameRunningAsync(SessionRecord record, string name)
    {
        renaming.Add(record.Id);
        try
        {
            var old = record.ClaudeName;
            // Where the transcript ends now: a title written after it is the user's, not the stale old one.
            long? size = null;
            if (Services is { } services && record.ClaudeSessionId is { Length: > 0 } conversation && WslPaths.Parse(record.Cwd, WslShare) is null)
            {
                try { size = (await services.CustomTitleAsync(ClaudeRegistry.Home(), conversation)).Size; }
                catch (HostServiceException e) { Trace.WriteLine($"rename: {record.Id} transcript not read: {e.Message}"); }
            }
            if (!await TypeIntoAsync(record.Id, "/rename " + name)) return;
            toldName[record.Id] = (old, name, DateTimeOffset.Now, size);
            if (record.Name == name) ShellActions.NameSynced(record, name);
            SaveSoon();
            Trace.WriteLine($"rename: {record.Id} told its name");
        }
        finally
        {
            renaming.Remove(record.Id);
        }
    }
}
