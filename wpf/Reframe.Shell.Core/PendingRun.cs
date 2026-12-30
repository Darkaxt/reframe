namespace Reframe.Shell.Core;

/// <summary>A task's run, or a message for a thread, that waits in memory until its thread can take it.</summary>
public sealed class PendingRun(ScheduledTask task, DateTimeOffset since)
{
    public ScheduledTask Task { get; } = task;
    public DateTimeOffset Since { get; } = since;
    /// <summary>The thread that sent it; null when none did.</summary>
    public string? Sender => Wake is not null && AskerId is { Length: > 0 } asker && asker != Task.TargetThreadId ? asker : null;
    /// <summary>What was done for it while it waited.</summary>
    public WaitMarks Marks { get; set; }
    /// <summary>Since when something other than its thread's work holds it (<see cref="MessageWaits.NoticesDue"/>).</summary>
    public DateTimeOffset? HeldSince { get; set; }
    /// <summary>Its thread was ended on purpose while it waited: the thread that did, or "" for the user.</summary>
    public string? EndedBy { get; set; }
    /// <summary>Its place in its thread's queue: when it was sent (a held message keeps its first time across a
    /// restart), the oldest going in first.</summary>
    public DateTimeOffset Order { get; init; } = since;
    /// <summary>Since when it waits for its thread to take it (TaskWaitLimit): time paused does not count.</summary>
    public DateTimeOffset WaitingSince { get; set; } = since;
    /// <summary>A scheduled run: the task's runs before it was taken, written back if the shell stops before it is
    /// given (then it is due again at the next start).</summary>
    public TaskRuns? Before { get; init; }
    public DateTimeOffset? ResumedAt { get; set; }
    public bool Busy { get; set; }
    /// <summary>For a wake-up: the thread that sent it, told when it could not be delivered.</summary>
    public string? AskerId { get; init; }
    /// <summary>The text to type instead of the task's prompt: a wake-up from another thread (message_thread), which
    /// is not a saved task (nothing of it is written, only a failure is told).</summary>
    public string? Wake { get; init; }
    /// <summary>A message_thread message without wake: held again instead of resuming its thread, should the thread
    /// end before it is typed in.</summary>
    public HeldMessage? HoldIfEnded { get; init; }
    /// <summary><see cref="HeldMessage.Awaits"/>: whose wait for the thread's report starts as it is typed in.</summary>
    public string? Awaits { get; init; }
    /// <summary><see cref="HeldMessage.ReportOf"/>: dropped if its thread no longer lists the target as its parent.</summary>
    public string? ReportOf { get; init; }
    /// <summary>When its wait for a report was armed, and the arm before (back if not taken).</summary>
    public double? ArmedAt { get; set; }
    public double? PriorArmedAt { get; set; }
    /// <summary>A watch's wake: the new item lines it brings (more merge in while it waits, <see cref="Found"/>), typed in as
    /// <see cref="Watches.WakeText"/>. A watch's run is a saved task's run (unlike <see cref="Wake"/>).</summary>
    public List<string>? WatchItems { get; set; }
    /// <summary>What the watch found once this wake was being typed in: not in its text, so for the next one.</summary>
    public List<string>? Later { get; private set; }
    /// <summary>A task's run of before a restart: the text it had then.</summary>
    public string? Captured { get; private set; }
    /// <summary>The log told it waits for the user's unsent prompt.</summary>
    public bool WaitedForUser { get; set; }
    /// <summary>The top bar's Continue: its thread stays paused until it is typed in (the rest of the queue follows it).</summary>
    public bool Continues { get; set; }
    /// <summary>Dropped while it was being given: a Continue (a new Pause, the user's prompt), a word to go on, or the run of a task that was
    /// deleted or moved. Not written any more (<see cref="IsLive"/>); a Continue written already does not unmark the thread.</summary>
    public bool Superseded { get; set; }
    /// <summary>In a batch waiting for its turn to type (not written yet: kept if the shell stops meanwhile).</summary>
    public bool Typing { get; set; }
    /// <summary>The start of the thread that it opens is on its way to the host: it was given, whatever the shell still learns of it (#1013).</summary>
    public bool Committed { get; set; }
    /// <summary>The thread status the log last said it waits for (told once per status).</summary>
    public string? WaitedFor { get; set; }
    /// <summary><see cref="HeldMessage.GoesOn"/>.</summary>
    public bool GoesOn { get; init; }
    /// <summary><see cref="HeldMessage.Theirs"/>.</summary>
    public bool Theirs { get; init; }
    /// <summary>It got its Enter and it is not known whether it arrived: looked for, and not typed in again meanwhile.</summary>
    public UnsureDelivery? Unsure { get; set; }
    /// <summary>The file its text went to, for a long one.</summary>
    public string? File { get; set; }
    /// <summary>A kept run whose task was deleted, or handed to another thread, before it came back: nothing is done for it.</summary>
    public bool Gone { get; private init; }

    /// <summary><see cref="HeldMessage.About"/>.</summary>
    public WaitKey? About { get; init; }
    /// <summary>The wait whose result it is, or that it tells of: it is of no use without that one.</summary>
    public WaitKey? Wait => About ?? (Wake is null && Task.IsWait ? WaitKey.Of(Task) : null);

    /// <summary>What it types in: a wake-up's text, a watch's new items, a wait's result, else the task's prompt.</summary>
    public string Text => Wake ?? Captured ?? (WatchItems is { } items ? Task.IsWait ? Waits.ResultText(Task, items) : Watches.WakeText(Task, items) : ScheduledTasks.RunText(Task));

    /// <summary>A kept message as a run again. One that was a task's run is that run again: it holds the task's place, and what becomes of it is
    /// the task's result (#972).</summary>
    /// <param name="resume">Without it, it is held again if its thread has ended by then.</param>
    public static PendingRun Of(HeldMessage message, bool resume, IEnumerable<ScheduledTask> tasks, DateTimeOffset now, string? reportOf = null)
    {
        var order = DateTimeOffset.FromUnixTimeMilliseconds(message.HeldAt);
        if (message.Run is { } kept && message.TaskIn(tasks) is { } its)
            return new(its, now) { Order = order, Before = kept.Before, WatchItems = kept.WatchItems, Captured = message.Text, Unsure = message.Unsure(), Marks = message.Marks };
        var task = new ScheduledTask($"wake-{Guid.NewGuid():N}", "heartbeat", message.TargetName, message.Text, "ACTIVE", "", message.TargetId, "important", 0, 0, new Dictionary<string, object>());
        return new(task, now)
        {
            Wake = message.Text, AskerId = message.AskerId, HoldIfEnded = resume ? null : message, Awaits = message.Awaits, ReportOf = message.ReportOf ?? reportOf,
            Order = order, Continues = message.Continues, GoesOn = message.GoesOn, Theirs = message.Theirs, Unsure = message.Unsure(), Gone = message.Run is not null, About = message.About, Marks = message.Marks,
        };
    }

    /// <summary>What a stop of Reframe does with it. Nothing: it was dropped. Given: it counts as run, and only what its watch found since is kept.
    /// LookedFor: it was typed in and is not known to have arrived. Message: it is held. Items: they stay with their watch. DueAgain: the task's
    /// runs are written back.</summary>
    public enum Stop { Nothing, Given, LookedFor, Message, Items, DueAgain }

    public Stop AtStop => Superseded ? Stop.Nothing : Committed ? Stop.Given : Unsure is not null ? Stop.LookedFor : Wake is not null ? Stop.Message
        : WatchItems is not null ? Stop.Items : Before is not null ? Stop.DueAgain : Stop.Given;

    /// <summary>As it is kept for the next start.</summary>
    public HeldMessage Keep(DateTimeOffset now) =>
        new HeldMessage(Task.TargetThreadId, Task.Name, AskerId ?? "", "", Text, Order.ToUnixTimeMilliseconds(), Wake: HoldIfEnded is null, KeptSince: now.ToUnixTimeMilliseconds(),
            Continues: Continues, Awaits: Awaits, ReportOf: ReportOf, GoesOn: GoesOn, Theirs: Theirs, Run: Wake is null ? new TaskRun(Task.Id, Before, WatchItems, Wait?.Revision, Task.CreatedAt) : null, About: About, Marks: Marks).With(Unsure);

    /// <summary>Whether its task was deleted or handed to another thread since. A task that cannot be read now is not deleted; one made at another
    /// time is another one with its id (a host of before 0.11.0.269 still gives a deleted task's id again). An edit leaves that time.</summary>
    public bool Orphaned(IEnumerable<ScheduledTask> tasks, Func<string, bool> exists) =>
        Wake is null && (tasks.FirstOrDefault(t => t.Id == Task.Id) is { } its ? its.TargetThreadId != Task.TargetThreadId || its.CreatedAt != Task.CreatedAt : !exists(Task.Id));

    /// <summary>Whether it is still to be given: the run that waits under its id, not dropped, and of a task that is there for its thread. Whoever
    /// types it in asks this and not the run as it was when it began (#972).</summary>
    /// <param name="its">Its task as it is on the disk now; null when it cannot be read or is no more.</param>
    /// <param name="exists">Whether a task of that id is there.</param>
    public bool IsLive(IReadOnlyDictionary<string, PendingRun> waiting, Func<string, ScheduledTask?> its, Func<string, bool> exists) =>
        !Superseded && waiting.GetValueOrDefault(Task.Id) == this && (Wake is not null || !Orphaned(its(Task.Id) is { } now ? [now] : [], exists));

    /// <summary>The watch found more. What is being typed in, or was, does not hold it.</summary>
    public void Found(IReadOnlyList<string> items)
    {
        if (Typing || Committed || Unsure is not null) Later = Watches.Merge(Later ?? [], items);
        else
        {
            WatchItems = Watches.Merge(WatchItems ?? [], items);
            Captured = null;
        }
    }

    /// <summary>It was not typed in after all, and waits for its turn again.</summary>
    public void WaitsAgain()
    {
        Unsure = null;
        if (Later is not { } later) return;
        Later = null;
        Found(later);
    }

    /// <summary>What goes in together, oldest first. The user's own words leave the older word to go on out: it stays in the queue, and goes
    /// once they are taken (#940).</summary>
    public static List<PendingRun> Together(IEnumerable<PendingRun> waiting)
    {
        var all = waiting.OrderBy(r => r.Order).ToList();
        return all.Any(r => r.Theirs) ? [.. all.Where(r => !r.GoesOn)] : all;
    }
}
