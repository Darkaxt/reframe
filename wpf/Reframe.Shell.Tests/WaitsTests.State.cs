using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A watch's or a wait's state that cannot be read for a moment (#1108): nothing is lost or told twice for it.</summary>
public partial class WaitsTests
{
    static FileStream HoldState(string id) => new(Path.Combine(ShellController.TasksDir, id, Watches.StateFile), FileMode.Open, FileAccess.Read, FileShare.None);

    static void LookAt(ShellController shell, params string[] found) => shell.WatchSucceeded(shell.LookOf(shell.ScheduledTasksList.Single(t => t.Id == "t")),
        [.. found.Select(v => new KeyValuePair<string, string>(v, $"{v} new"))], truncated: false, newOnly: false, baselineNone: false);

    static TaskRuns RunsOf(string id) => ScheduledTasks.ReadRuns(ShellController.TasksDir, id);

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
    public void AResultTriedAgainOutlastsAStateThatCannotBeRead() => WpfThread.Run(() =>
    {
        Save(Fields("w", "b"));
        Watches.WriteState(ShellController.TasksDir, "w", new WatchState("", [], 0));
        var looked = 0;
        var shell = Shell(() =>
        {
            looked++;
            return Ended;
        });
        // First it cannot be saved, then not be read again: each time it is given at the next try.
        using (HoldState("w")) shell.TickWaits(Now);
        shell.TickWaits(Now.AddHours(5));
        Assert.Equal([Passed], Watches.ReadState(ShellController.TasksDir, "w")!.Pending!);
        using (HoldState("w")) shell.TickWaits(Now.AddHours(10));
        Assert.Equal(2, RunsOf("w").Runs);
        shell.TickWaits(Now.AddHours(10));
        Assert.Equal((3, 1), (RunsOf("w").Runs, looked));
    });

    [Fact]
    public void WhatIsKeptAtAStopOutlastsAStateThatCannotBeRead() => WpfThread.Run(() =>
    {
        Save(Watch("t", "a", "github-releases:o/r"), Fields("w", "a2"), Fields("v", "b"));
        foreach (var id in new[] { "w", "v" }) Watches.WriteState(ShellController.TasksDir, id, new WatchState("", [], 0));
        var shell = Shell(() => Ended);
        LookAt(shell, "v1");
        LookAt(shell, "v1", "v2");
        // At the stop: nothing of it can be saved with its task (v's result waits for its next try).
        using (HoldState("t"))
        using (HoldState("w"))
        using (HoldState("v"))
        {
            shell.TickWaits(Now);
            shell.KeepPendingMessages();
        }
        shell = Restarted();
        AssertAllWait();
        shell.KeepPendingMessages();
        // At the start: claimed at a later tick, and not looked at meanwhile.
        using (HoldState("t"))
        using (HoldState("w"))
        using (HoldState("v"))
        {
            shell = Restarted();
            shell.StartDue(Now);
            shell.TickWaits(Now);
            foreach (var thread in new[] { "a", "a2", "b" }) Assert.Empty(shell.RunsFor(thread));
        }
        shell.StartDue(Now);
        AssertAllWait();
        shell.StartDue(Now);
        AssertAllWait();
        Assert.Null(Watches.ReadState(ShellController.TasksDir, "t")!.Pending);

        ShellController Restarted()
        {
            var next = Shell(() => Ended);
            next.RestoreUnsureRuns();
            next.RestoreWatchWakes();
            return next;
        }
        void AssertAllWait()
        {
            Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a")).WatchItems!);
            foreach (var thread in new[] { "a2", "b" }) Assert.Equal([Passed], Assert.Single(shell.RunsFor(thread)).WatchItems!);
        }
    });
}
