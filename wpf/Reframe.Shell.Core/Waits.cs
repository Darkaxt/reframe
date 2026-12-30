using System.Globalization;
using System.Text.Json;

namespace Reframe.Shell.Core;

public enum WaitState { Going, Ended, Gone, Failed }

/// <summary>What a look at a wait's target found (<c>reframe-host --wait-look</c>, its tasks/wait.rs). <paramref name="Text"/> is made there, with
/// the names from GitHub on one line, cut and quoted.</summary>
public sealed record WaitAnswer(WaitState State, string Text)
{
    /// <summary>The line of JSON the host writes; anything else is a look that failed.</summary>
    public static WaitAnswer Of(string output)
    {
        try
        {
            using var doc = JsonDocument.Parse(output);
            var text = doc.RootElement.GetProperty("text").GetString() ?? "";
            return new(doc.RootElement.GetProperty("state").GetString() switch
            {
                "going" => WaitState.Going,
                "ended" => WaitState.Ended,
                "gone" => WaitState.Gone,
                _ => WaitState.Failed,
            }, text);
        }
        catch (Exception e) when (e is JsonException or KeyNotFoundException or InvalidOperationException)
        {
            return new(WaitState.Failed, "the look gave no readable answer");
        }
    }
}

/// <summary>One setting up of a wait: its task and that task's <c>updated_at</c>, which grows each time the thread sets up the same wait again.
/// Whatever is queued or kept for a wait carries it, and is not given once the task is gone or was set up again.</summary>
public sealed record WaitKey(string Id, long Revision)
{
    public static WaitKey Of(ScheduledTask task) => new(task.Id, task.UpdatedAt);
}

/// <summary>What is shown of what a thread waits for.</summary>
/// <param name="What"><c>the GitHub run "CI" of owner/repo</c>, as it follows "waits for".</param>
/// <param name="Monitors">It set up a wait with the tool <c>monitor</c>, which can be stopped. Otherwise it is a one-time task of its own.</param>
public sealed record WaitDisplay(string What, DateTimeOffset Since, bool Monitors)
{
    public string Line(DateTimeOffset now) => $"Waiting for {What}" + (Monitors ? $", since {Pauses.At(Since, now)}" : "");
}

/// <summary>Threads that wait for work that ends by itself (docs/monitor-spec.md): a scheduled task with <c>wait_for</c>. The pure parts; the shell
/// looks and tells (ShellController.Waits.cs).</summary>
public static class Waits
{
    public static readonly TimeSpan Every = TimeSpan.FromMinutes(1);
    /// <summary>So many looks failing in a row are told to the thread.</summary>
    public const int FailuresTold = 5;
    /// <summary>A one-time task due within this time counts as waiting for it; a later one is a plan.</summary>
    public static readonly TimeSpan OneTimeWithin = TimeSpan.FromHours(2);

    /// <summary>What the thread is told at the end, then what it wanted to do with it.</summary>
    public static string ResultText(ScheduledTask task, IReadOnlyList<string> result)
    {
        var text = $"[Reframe: your wait for {task.WaitWhat} is over ({task.Id})]\n{string.Join('\n', result)}";
        return task.Prompt.Trim() is { Length: > 0 } then ? $"{text}\n\n{then}" : text;
    }

    /// <summary>What a target that is not there any more is told as.</summary>
    public static string GoneText(string why) => $"How it ended is not known. {why}";

    public static string FailingText(ScheduledTask task, string why) =>
        $"[Reframe: {task.WaitWhat} could not be looked at {FailuresTold} times in a row ({why}). The wait goes on; delete_task with the id {task.Id} ends it.]";

    public static string LongText(ScheduledTask task) =>
        $"[Reframe: {task.WaitWhat} still runs after {task.TellAfter} minutes. The wait goes on, and you get a message when it has ended; delete_task with the id {task.Id} ends it.]";

    /// <summary>Whether it runs once more only, soon enough to count as waiting.</summary>
    /// <param name="due">When it is due next (<see cref="ScheduledTasks.NextDue"/>).</param>
    public static bool IsOneTime(ScheduledTask task, DateTimeOffset? due, DateTimeOffset now) =>
        task is { Active: true, NewChat: false, IsWatch: false, IsWait: false } && due is { } at && at <= now + OneTimeWithin && Recurrence.Parse(task.RRule)?.Count == 1;

    /// <summary>What one thread waits for: its waits, oldest first, else its next one-time task.</summary>
    /// <param name="oneTime">Its one-time tasks that count (<see cref="IsOneTime"/>), with when they are due.</param>
    public static WaitDisplay? Of(IEnumerable<ScheduledTask> waits, IEnumerable<(ScheduledTask Task, DateTimeOffset At)> oneTime, DateTimeOffset now)
    {
        static DateTimeOffset Made(ScheduledTask task) => DateTimeOffset.FromUnixTimeMilliseconds(task.CreatedAt);
        var (monitored, own) = (waits.OrderBy(t => t.CreatedAt).ThenBy(t => t.Id, StringComparer.Ordinal).ToList(), oneTime.OrderBy(t => t.At).ToList());
        var more = monitored.Count + own.Count - 1 is > 0 and var rest ? $" and {rest} more" : "";
        if (monitored.Count > 0) return new(monitored[0].WaitWhat + more, Made(monitored[0]), true);
        return own.Count > 0 ? new($"its task \"{Short(own[0].Task.Name)}\" at {Pauses.At(own[0].At, now)}{more}", Made(own[0].Task), false) : null;
    }

    /// <summary>What the lists of tasks say of a wait beside its name.</summary>
    /// <param name="told">Its result is found and waits for the thread.</param>
    public static string Listed(ScheduledTask task, bool told, DateTimeOffset now) =>
        told ? "It has ended; the thread is told as soon as it can take it" : $"Since {Pauses.At(DateTimeOffset.FromUnixTimeMilliseconds(task.CreatedAt), now)}, looked at once a minute";

    static string Short(string name)
    {
        var line = string.Join(' ', name.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        return line.Length > 80 ? line[..79] + "…" : line;
    }

    /// <summary>Since when, as threads.json tells it.</summary>
    public static string Iso(DateTimeOffset at) => at.ToLocalTime().ToString("yyyy-MM-ddTHH:mm:sszzz", CultureInfo.InvariantCulture);
}
