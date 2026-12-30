using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A watch's or a wait's state that another program holds (#1108): nothing is lost or told twice for it.</summary>
public partial class WaitsTests
{
    static FileStream HoldState(string id, FileShare share = FileShare.None) => new(Path.Combine(ShellController.TasksDir, id, Watches.StateFile), FileMode.Open, FileAccess.Read, share);

    static FileStream HoldRuns(string id) => new(Path.Combine(ShellController.TasksDir, id, ScheduledTasks.RunsFile), FileMode.Open, FileAccess.Read, FileShare.None);

    static Task Release(FileStream held, int after) => Task.Run(() =>
    {
        Thread.Sleep(after);
        held.Dispose();
    });

    static void LookAt(ShellController shell, params string[] found) => shell.WatchSucceeded(shell.LookOf(shell.ScheduledTasksList.Single(t => t.Id == "t")),
        [.. found.Select(v => new KeyValuePair<string, string>(v, $"{v} new"))], truncated: false, newOnly: false, baselineNone: false);

    static TaskRuns RunsOf(string id) => ScheduledTasks.ReadRuns(ShellController.TasksDir, id);

    [Fact]
    public void AStateHeldForAMomentChangesNothing() => WpfThread.Run(() =>
    {
        Save(Watch("t", "a", "github-releases:o/r"));
        var shell = Shell();
        LookAt(shell, "v1");
        var released = Release(HoldState("t"), 100);
        LookAt(shell, "v1", "v2");
        released.GetAwaiter().GetResult();
        Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a")).WatchItems!);
        // At a stop: a reader that only keeps the file from being replaced (#1116).
        released = Release(HoldState("t", FileShare.Read), 100);
        shell.KeepPendingMessages();
        released.GetAwaiter().GetResult();
        Assert.Equal(["v2 new"], Watches.ReadState(ShellController.TasksDir, "t")!.Pending!);
    });

    [Fact]
    public void ATaskWhoseHistoryCannotBeReadIsNotTakenForOneThatNeverRan() => WpfThread.Run(() =>
    {
        var (once, often) = (Ordinary("t", "a"), Ordinary("u", "a2"));
        once["rrule"] = $"DTSTART:{Now.AddMinutes(-5).LocalDateTime:yyyyMMdd'T'HHmmss}\nRRULE:FREQ=DAILY;COUNT=1";
        often["rrule"] = "FREQ=MINUTELY;INTERVAL=5";
        Save(once, often);
        ScheduledTasks.WriteRuns(ShellController.TasksDir, "u", new TaskRuns(Now.AddMinutes(-9).ToUnixTimeMilliseconds(), 3, "delivered", null));
        var shell = Shell();
        var refused = new List<string>();
        shell.ActionRefused = (title, _) => refused.Add(title);
        using (HoldRuns("u"))
        {
            shell.StartDue(Now);
            shell.Finish(Assert.Single(shell.RunsFor("a")), true, "delivered");
            // It can be read again only after the scheduler gave up: once more would be a second run (#1105).
            var released = Release(HoldRuns("t"), 750);
            shell.StartDue(Now);
            released.GetAwaiter().GetResult();
            Assert.Empty(shell.RunsFor("a"));
            Assert.Empty(shell.RunsFor("a2"));
            shell.RunTaskNow(shell.ScheduledTasksList.Single(t => t.Id == "u"));
            Assert.Single(refused);
        }
        shell.StartDue(Now);
        Assert.Empty(shell.RunsFor("a"));
        Assert.Equal((1, "delivered"), (RunsOf("t").Runs, RunsOf("t").LastResult));
        // What is told of a run while the history cannot be read does not empty it.
        var run = Assert.Single(shell.RunsFor("a2"));
        using (HoldRuns("u")) shell.Finish(run, true, "delivered");
        Assert.Equal(4, RunsOf("u").Runs);
        shell.StartDue(Now);
        Assert.Empty(shell.RunsFor("a2"));
    });

    [Fact]
    public void ASavedResultThatCannotBeReadAtTheStartIsGivenOnce() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a2"));
        var shell = Shell(() => Ended);
        shell.TickWaits(Now);
        shell.KeepPendingMessages();
        // Its target is gone by the next start (#1117).
        var looked = 0;
        shell = Shell(() =>
        {
            looked++;
            return new(WaitState.Gone, "");
        });
        using (HoldState("w"))
        {
            shell.RestoreWatchWakes();
            shell.TickWaits(Now);
            Assert.Empty(shell.RunsFor("a2"));
        }
        shell.TickWaits(Now);
        shell.TickWaits(Now);
        var run = Assert.Single(shell.RunsFor("a2"));
        Assert.Equal([Passed], run.WatchItems!);
        shell.Finish(run, true, "delivered");
        shell.TickWaits(Now);
        Assert.Empty(shell.RunsFor("a2"));
        Assert.Equal((false, 0), (Kept("w"), looked));
    });

    [Fact]
    public void AKeptNoteThatAWaitGoesOnIsDroppedOnlyForAResult() => WpfThread.Run(() =>
    {
        foreach (var saved in new[] { false, true })
        {
            Clear();
            Save(Fields("w", "a2", minutesAgo: 100));
            var shell = Shell();
            shell.TickWaits(Now);
            shell.KeepPendingMessages();
            var wait = ScheduledTasks.Read(ShellController.TasksDir, "w")!;
            if (saved)
                Watches.WriteState(ShellController.TasksDir, "w", Watches.ReadState(ShellController.TasksDir, "w")! with { Pending = [Passed], PendingFor = wait.UpdatedAt });
            shell = Shell();
            using (HoldState("w"))
            {
                shell.RestoreWatchWakes();
                shell.TickWaits(Now);
                shell.DeliverHeld(Now);
                // Whether there is a result is not known yet (#1118).
                Assert.Equal(Waits.LongText(wait), Assert.Single(shell.RunsFor("a2")).Text);
            }
            shell.TickWaits(Now);
            var run = Assert.Single(shell.RunsFor("a2"));
            Assert.Equal(saved ? Waits.ResultText(wait, [Passed]) : Waits.LongText(wait), run.Text);
            shell.Finish(run, true, "delivered");
            shell.TickWaits(Now.AddMinutes(2));
            shell.DeliverHeld(Now);
            Assert.Empty(shell.RunsFor("a2"));
        }
    });

    [Fact]
    public void ALookThatCannotReadTheStateNotesNothing() => WpfThread.Run(() =>
    {
        Save(Watch("t", "a", "github-releases:o/r"));
        var shell = Shell();
        LookAt(shell, "v1");
        var before = RunsOf("t");
        using (HoldState("t"))
        {
            LookAt(shell, "v1", "v2");
            shell.WatchFailed(shell.LookOf(shell.ScheduledTasksList.Single()), "source error: x");
        }
        Assert.Empty(shell.RunsFor("a"));
        Assert.Equal(before, RunsOf("t"));
        var state = Watches.ReadState(ShellController.TasksDir, "t")!;
        Assert.Equal((1, 0), (state.Items.Count, state.Failures));
        LookAt(shell, "v1", "v2");
        LookAt(shell, "v1", "v2");
        Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a")).WatchItems!);
        Assert.Equal(1, RunsOf("t").Runs);
    });

    [Fact]
    public void AnUnreadableStateHoldsUpOnlyItsOwnWatch() => WpfThread.Run(() =>
    {
        var (watch, other) = (Watch("t", "a"), Ordinary("u", "a2"));
        watch["rrule"] = other["rrule"] = "FREQ=MINUTELY;INTERVAL=5";
        Save(watch, other);
        Watches.WriteState(ShellController.TasksDir, "t", new WatchState("", [], 0));
        var shell = Shell();
        using (HoldState("t"))
        {
            shell.StartDue(Now);
            Assert.Single(shell.RunsFor("a2"));
            Assert.Equal(new TaskRuns(null, 0, null, null), RunsOf("t"));
            Assert.NotNull(TasksDialog.NextOf(shell.ScheduledTasksList.Single(t => t.Id == "t"), RunsOf("t")));
        }
        shell.StartDue(Now);
        Assert.StartsWith("source error", RunsOf("t").LastResult);
    });

    [Fact]
    public void AKeptResultThatCannotBeReadIsTriedAgain() => WpfThread.Run(() =>
    {
        Save(Fields("w", "b"));
        var looked = 0;
        var shell = Shell(() =>
        {
            looked++;
            return Ended;
        });
        shell.TickWaits(Now);
        using (HoldState("w")) shell.TickWaits(Now.AddHours(5));
        Assert.Equal(1, RunsOf("w").Runs);
        shell.TickWaits(Now.AddHours(5));
        Assert.Equal((2, 1), (RunsOf("w").Runs, looked));
    });

    [Fact]
    public void AStopAndAStartGoOnWithAStateThatCannotBeRead() => WpfThread.Run(() =>
    {
        Save(Watch("t", "a", "github-releases:o/r"), Fields("w", "a2"));
        var shell = Shell(() => Ended);
        LookAt(shell, "v1");
        LookAt(shell, "v1", "v2");
        shell.TickWaits(Now);
        using (HoldState("t")) shell.KeepPendingMessages();
        // The file is as it was, not an empty one, and the other run is kept.
        Assert.Equal(["v1", "v2"], Watches.ReadState(ShellController.TasksDir, "t")!.Items.Keys);
        Assert.Equal([Passed], Watches.ReadState(ShellController.TasksDir, "w")!.Pending!);
        using (HoldState("t"))
        {
            shell = Shell();
            shell.RestoreWatchWakes();
        }
        Assert.Equal([Passed], Assert.Single(shell.RunsFor("a2")).WatchItems!);
    });
}
