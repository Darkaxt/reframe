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
public sealed record HeldMessage(string TargetId, string TargetName, string AskerId, string AskerName, string Text, long HeldAt, bool Wake = false, long? KeptSince = null, bool Continues = false, string? Awaits = null, string? ReportOf = null, long? NotBefore = null, bool GoesOn = false,
    long? UnsureSince = null, string? UnsureText = null, int UnsureClient = 0, bool UnsureEntered = true)
{
    /// <summary>What is not known of it, or null.</summary>
    public UnsureDelivery? Unsure() => UnsureSince is { } since ? new(new SentText(UnsureText ?? Text), DateTimeOffset.FromUnixTimeMilliseconds(since), UnsureClient, UnsureEntered) : null;

    /// <summary>The message as it is kept while it is not known whether it arrived; null: that is over.</summary>
    public HeldMessage With(UnsureDelivery? unsure) => this with
    {
        UnsureSince = unsure?.Since.ToUnixTimeMilliseconds(), UnsureText = unsure?.Text.Text, UnsureClient = unsure?.Client ?? 0, UnsureEntered = unsure?.Entered ?? true,
    };
}

/// <summary>The held messages, kept in one JSON file (the profile's <c>messages/held.json</c>); a missing or corrupt
/// file is empty.</summary>
public static class HeldMessages
{
    public static List<HeldMessage> Load(string file)
    {
        try
        {
            return JsonSerializer.Deserialize<List<HeldMessage>>(File.ReadAllText(file))?.Where(m => m is { TargetId: not null, Text: not null }).ToList() ?? [];
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or NotSupportedException)
        {
            return [];
        }
    }

    /// <summary>Written to a temporary file that then replaces it.</summary>
    public static void Save(string file, IReadOnlyList<HeldMessage> messages)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var temp = file + ".tmp";
        File.WriteAllText(temp, JsonSerializer.Serialize(messages));
        File.Move(temp, file, overwrite: true);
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
