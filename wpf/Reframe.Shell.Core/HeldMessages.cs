using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>A message for an ended thread (message_thread without wake), held until that thread next runs; or one that
/// waited for its thread when the shell stopped (an update's restart, Reload, Quit), kept for the next start.</summary>
/// <param name="Text">The full text to type in, with its "[message from …]" header.</param>
/// <param name="Wake">Delivered at the next tick even when its thread has ended (resumed then), as message_thread's
/// wake: true; else it waits for its thread to run.</param>
/// <param name="HeldAt">When it was sent: its place in its thread's queue.</param>
/// <param name="KeptSince">When its <see cref="LongMessages.KeepFor"/> started, if not <paramref name="HeldAt"/> (a notice
/// queued ahead of older ones, a message kept at a stop, a thread's pause released).</param>
/// <param name="Continues">The top bar's Continue kept at a stop: its thread stays paused until it is typed in.</param>
/// <param name="Awaits">Who awaits the target's report once this is typed in (SubthreadReports): "parent" for its working
/// parent (whichever it is then), "sender" for the sender; null for nobody.</param>
/// <param name="ReportOf">A report passed on for this thread (its last turn): given only while the target is still its
/// working parent.</param>
/// <param name="NotBefore">When its thread's provider takes requests again (its limit was reached): not typed in before.</param>
/// <param name="GoesOn">Reframe's word to go on after that limit, or after an error: of no use once the thread went on, or ended.</param>
/// <param name="UnsureSince">When it got its Enter, if it is not known whether it arrived (<see cref="UnsureDelivery"/>): not typed in again before
/// that is known.</param>
/// <param name="UnsureText">All that was typed in then.</param>
/// <param name="UnsureClient">The process it was typed into.</param>
/// <param name="UnsureEntered"><see cref="UnsureDelivery.Entered"/>.</param>
/// <param name="UnsureOwn"><see cref="UnsureDelivery.Own"/>; not when an older file does not say.</param>
/// <param name="UnsureBegun"><see cref="UnsureDelivery.Begun"/>.</param>
/// <param name="Theirs">The user's own words (a broadcast of theirs, Continue): they make an older word to go on obsolete once they are taken.</param>
/// <param name="Run">The task's run that it is, for one that was typed in and is not known to have arrived.</param>
/// <param name="About">The wait that a note of Reframe's own tells of (it still runs, it cannot be looked at).</param>
/// <param name="CleanUp">No message: only the record of a text without an Enter that may still stand in the prompt, and goes before the next one
/// (<see cref="HeldMessages.TakeCleanUps"/>).</param>
/// <param name="Told">Its sender was told that it waits.</param>
/// <param name="Drops">No message: the thread's Continue, or else its word to go on, was dropped while the files of before were not read; it goes for those in them.</param>
public sealed record HeldMessage(string TargetId, string TargetName, string AskerId, string AskerName, string Text, long HeldAt, bool Wake = false, long? KeptSince = null, bool Continues = false, string? Awaits = null, string? ReportOf = null, long? NotBefore = null, bool GoesOn = false,
    long? UnsureSince = null, string? UnsureText = null, int UnsureClient = 0, bool UnsureEntered = true, bool UnsureOwn = false, bool UnsureBegun = false,
    bool Theirs = false, TaskRun? Run = null, bool CleanUp = false, WaitKey? About = null, bool Told = false, bool Drops = false)
{
    /// <summary>What is not known of it, or null.</summary>
    public UnsureDelivery? Unsure() => UnsureSince is { } since ? new(new SentText(UnsureText ?? Text), DateTimeOffset.FromUnixTimeMilliseconds(since), UnsureClient, UnsureEntered, UnsureOwn, UnsureBegun) : null;

    /// <summary>A record of what is dropped: the thread's Continue, or its word to go on of up to <paramref name="at"/>.</summary>
    public static HeldMessage Dropped(string targetId, bool continues, DateTimeOffset at) =>
        new(targetId, "", "", "Reframe", "", at.ToUnixTimeMilliseconds(), Continues: continues, GoesOn: !continues, Drops: true);

    /// <summary>Whether this record drops the message.</summary>
    public bool Covers(HeldMessage message) => message.TargetId == TargetId && (Continues ? message.Continues : message.GoesOn && message.HeldAt <= HeldAt);

    /// <summary>The message as it is kept while it is not known whether it arrived; null: that is over.</summary>
    public HeldMessage With(UnsureDelivery? unsure) => this with
    {
        UnsureSince = unsure?.Since.ToUnixTimeMilliseconds(), UnsureText = unsure?.Text.Text, UnsureClient = unsure?.Client ?? 0, UnsureEntered = unsure?.Entered ?? true,
        UnsureOwn = unsure?.Own ?? false, UnsureBegun = unsure?.Begun ?? false,
    };

    /// <summary>The task it is a run of; null when that was deleted (another one can have its id), its runs go to another thread now, or it is a wait
    /// that was set up again.</summary>
    public ScheduledTask? TaskIn(IEnumerable<ScheduledTask> tasks) =>
        Run is { } run ? tasks.FirstOrDefault(t => t.Id == run.TaskId && t.TargetThreadId == TargetId && !t.NewChat && (run.Revision ?? t.UpdatedAt) == t.UpdatedAt
            && (run.Created ?? t.CreatedAt) == t.CreatedAt) : null;
}

/// <summary>Which run of which task a kept message is.</summary>
/// <param name="Before">The task's runs before it was taken.</param>
/// <param name="WatchItems">The items a watch's wake brings.</param>
/// <param name="Revision">For a wait's result: <see cref="WaitKey.Revision"/>.</param>
/// <param name="Created">When its task was made, which tells it from another one with its id; not in a file of before 0.11.0.269.</param>
public sealed record TaskRun(string TaskId, TaskRuns? Before = null, List<string>? WatchItems = null, long? Revision = null, long? Created = null);

/// <summary>The held messages, kept in one JSON file (the profile's <c>messages/held.json</c>); a missing or corrupt
/// file is empty, one that cannot be read just now is an error (#1115).</summary>
public static class HeldMessages
{
    /// <param name="patient"><see cref="SharedFile.ReadText"/>.</param>
    public static List<HeldMessage> Load(string file, bool patient = true)
    {
        try
        {
            if (SharedFile.ReadText(file, patient) is not { } text) return [];
            return JsonSerializer.Deserialize<List<HeldMessage>>(text)?.Where(m => m is { TargetId: not null, Text: not null }).ToList() ?? [];
        }
        catch (Exception e) when (e is JsonException or NotSupportedException)
        {
            return [];
        }
    }

    /// <summary>Written to a temporary file that then replaces it.</summary>
    public static void Save(string file, IReadOnlyList<HeldMessage> messages, bool patient = true)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var temp = file + ".tmp";
        File.WriteAllText(temp, JsonSerializer.Serialize(messages));
        SharedFile.Replace(temp, file, patient);
    }

    /// <summary>What tells it from another message; when its 14 days began does not.</summary>
    public static string Key(HeldMessage message) => JsonSerializer.Serialize(message with { KeptSince = null });

    /// <summary>Puts what a later file holds behind <paramref name="messages"/>: what was dropped then goes, and a message that is in both counts once.</summary>
    public static void Append(List<HeldMessage> messages, IReadOnlyList<HeldMessage> later)
    {
        messages.RemoveAll(m => later.Any(d => d.Drops && d.Covers(m)));
        var known = messages.Select(Key).ToHashSet();
        messages.AddRange(later.Where(m => !m.Drops && !known.Contains(Key(m))));
    }

    /// <summary>What may still stand in a thread's prompt, as it is kept for the next start beside the messages (#1024).</summary>
    public static HeldMessage CleanUpOf(string targetId, UnsureDelivery left, DateTimeOffset now) =>
        new HeldMessage(targetId, "", "", "Reframe", "", now.ToUnixTimeMilliseconds(), CleanUp: true).With(left);

    /// <summary>Removes and returns these: thread id → record.</summary>
    public static Dictionary<string, UnsureDelivery> TakeCleanUps(List<HeldMessage> messages)
    {
        var all = messages.Where(m => m.CleanUp).ToList();
        messages.RemoveAll(m => m.CleanUp);
        return all.Where(m => m.Unsure() is not null).GroupBy(m => m.TargetId).ToDictionary(g => g.Key, g => g.Last().Unsure()!);
    }

    /// <summary>Removes and returns the messages for <paramref name="targetId"/>, oldest first.</summary>
    public static List<HeldMessage> TakeFor(List<HeldMessage> messages, string targetId)
    {
        var taken = messages.Where(m => m.TargetId == targetId).OrderBy(m => m.HeldAt).ToList();
        messages.RemoveAll(m => m.TargetId == targetId);
        return taken;
    }

    /// <summary>Removes and returns the messages held longer than <see cref="LongMessages.KeepFor"/>.</summary>
    public static List<HeldMessage> TakeExpired(List<HeldMessage> messages, DateTimeOffset now, Func<HeldMessage, bool>? spared = null)
    {
        var limit = (now - LongMessages.KeepFor).ToUnixTimeMilliseconds();
        bool Expired(HeldMessage m) => (m.KeptSince ?? m.HeldAt) < limit && spared?.Invoke(m) != true;
        var expired = messages.Where(Expired).ToList();
        messages.RemoveAll(Expired);
        return expired;
    }
}
