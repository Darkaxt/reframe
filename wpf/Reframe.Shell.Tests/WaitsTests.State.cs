using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A watch's or a wait's state that another program holds (#1108): nothing is lost or told twice for it.</summary>
public partial class WaitsTests
{
    static FileStream HoldState(string id) => new(Path.Combine(ShellController.TasksDir, id, Watches.StateFile), FileMode.Open, FileAccess.Read, FileShare.None);

    static void LookAt(ShellController shell, params string[] found) => shell.WatchSucceeded(shell.LookOf(shell.ScheduledTasksList.Single(t => t.Id == "t")),
        [.. found.Select(v => new KeyValuePair<string, string>(v, $"{v} new"))], truncated: false, newOnly: false, baselineNone: false);

    static TaskRuns RunsOf(string id) => ScheduledTasks.ReadRuns(ShellController.TasksDir, id);

    [Fact]
    public void AStateHeldForAMomentChangesNothing() => WpfThread.Run(() =>
    {
        Save(Watch("t", "a", "github-releases:o/r"));
        var shell = Shell();
        LookAt(shell, "v1");
        var held = HoldState("t");
        var released = Task.Run(() =>
        {
            Thread.Sleep(100);
            held.Dispose();
        });
        LookAt(shell, "v1", "v2");
        released.GetAwaiter().GetResult();
        Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a")).WatchItems!);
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
