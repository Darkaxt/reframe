using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Threads that wait for a GitHub run, checks or a gate job (docs/monitor-spec.md): what they are told, once, and what is shown meanwhile.</summary>
[Collection("theme")]
public partial class WaitsTests : IDisposable
{
    const string Target = "github-run:o/r#7", What = "the GitHub run \"CI\" of o/r";
    const string Passed = "The GitHub run \"CI\" of o/r passed after 12 min: https://github.com/o/r/actions/runs/7";
    static readonly DateTimeOffset Now = DateTimeOffset.Now;
    static readonly WaitAnswer Going = new(WaitState.Going, ""), Ended = new(WaitState.Ended, Passed), Failed = new(WaitState.Failed, "gh said \"no\"");

    public WaitsTests() => Clear();
    public void Dispose() => Clear();

    static void Clear()
    {
        if (Directory.Exists(ShellController.TasksDir)) Directory.Delete(ShellController.TasksDir, true);
        Directory.CreateDirectory(ShellController.MessagesDir);
        foreach (var file in Directory.GetFiles(ShellController.MessagesDir, "held*")) File.Delete(file);
    }

    static Dictionary<string, object> Fields(string id, string thread, string then = "", int minutesAgo = 10, string rrule = "FREQ=MINUTELY;INTERVAL=5")
    {
        var at = Now.AddMinutes(-minutesAgo).ToUnixTimeMilliseconds();
        return new()
        {
            ["id"] = id, ["name"] = $"Waiting for {What}", ["prompt"] = then, ["rrule"] = rrule, ["target_thread_id"] = thread, ["created_at"] = at, ["updated_at"] = at,
            ["wait_for"] = Target, ["wait_what"] = What, ["tell_after"] = 60L,
        };
    }

    static ScheduledTask Wait(string id, string thread, string then = "", int minutesAgo = 10) => ScheduledTasks.FromFields(Fields(id, thread, then, minutesAgo))!;

    /// <summary>A task that runs once more, in so many minutes.</summary>
    static ScheduledTask Once(string thread, int minutes, string count = ";COUNT=1") => new("once", "heartbeat", "Look at\nit", "Look.", "ACTIVE",
        $"FREQ=DAILY;BYHOUR={Now.AddMinutes(minutes).LocalDateTime.Hour};BYMINUTE={Now.AddMinutes(minutes).LocalDateTime.Minute}{count}", thread, "important",
        Now.ToUnixTimeMilliseconds(), Now.ToUnixTimeMilliseconds(), new Dictionary<string, object>());

    /// <summary>A shell with the threads a and a2 (they ask something, so that what is for them waits), b (ended, opened by a) and c (ready).</summary>
    static ShellController Shell(Func<WaitAnswer>? look = null)
    {
        var fixture = VisualFixture.Parse("""
            { "sessions": [
              { "id": "a", "claudeSessionId": "ca", "name": "A", "project": "p", "status": "waiting" },
              { "id": "a2", "claudeSessionId": "ca2", "name": "A2", "project": "p", "status": "waiting" },
              { "id": "b", "claudeSessionId": "cb", "name": "B", "project": "p", "ended": true },
              { "id": "c", "claudeSessionId": "cc", "name": "C", "project": "p", "status": "idle" } ] }
            """, @"C:\home", Now.ToUnixTimeMilliseconds());
        fixture.State.Sessions["b"].OpenedBy = "a";
        fixture.State.Windows.Clear();
        var shell = new ShellController { Fixture = fixture, State = fixture.State };
        shell.WaitLook = _ => Task.FromResult(look?.Invoke() ?? Going);
        shell.ReloadTasks();
        return shell;
    }

    static void Save(params Dictionary<string, object>[] waits)
    {
        foreach (var fields in waits) ScheduledTasks.Save(ShellController.TasksDir, fields);
    }

    /// <summary>As the tool monitor changes the thread's wait: the same task, with a later time.</summary>
    static void SetAgain(string id, string thread, DateTimeOffset at, string then = "")
    {
        var fields = Fields(id, thread, then);
        fields["updated_at"] = at.ToUnixTimeMilliseconds();
        Save(fields);
    }

    static bool Kept(string id) => File.Exists(Path.Combine(ShellController.TasksDir, id, ScheduledTasks.FileName));

    // ---------- the pure parts ----------

    [Fact]
    public void ReadsWhatALookFound()
    {
        Assert.Equal(new(WaitState.Ended, "It \"passed\""), WaitAnswer.Of("""{"state":"ended","text":"It \"passed\""}"""));
        Assert.Equal(Going, WaitAnswer.Of("""{"state":"going","text":""}"""));
        Assert.Equal(WaitState.Gone, WaitAnswer.Of("""{"state":"gone","text":"x"}""").State);
        foreach (var bad in new[] { "", "{}", "[]", "no", """{"state":3,"text":"x"}""", """{"state":"new","text":"x"}""" }) Assert.Equal(WaitState.Failed, WaitAnswer.Of(bad).State);
    }

    [Fact]
    public void TheResultComesWithWhatTheThreadWantedToDo()
    {
        Assert.Equal($"[Reframe: your wait for {What} is over (w)]\n{Passed}", Waits.ResultText(Wait("w", "a"), [Passed]));
        Assert.Equal($"[Reframe: your wait for {What} is over (w)]\n{Passed}\n\nMerge it.", new PendingRun(Wait("w", "a", "Merge it."), Now) { WatchItems = [Passed] }.Text);
    }

    [Fact]
    public void SaysSinceWhenItWaits()
    {
        var at = new DateTimeOffset(new DateTime(2026, 12, 30, 14, 5, 0, DateTimeKind.Local));
        var shown = new WaitDisplay(What, at, true);
        Assert.Equal($"Waiting for {What}, since 14:05", shown.Line(at.AddHours(1)));
        Assert.Equal($"Waiting for {What}, since 30 Dec 14:05", shown.Line(at.AddDays(1)));
        Assert.Equal($"{What} and 1 more", Waits.Of([Wait("w", "a"), Wait("v", "a", minutesAgo: 20)], [], Now)!.What);
        var once = Waits.Of([], [(Once("a", 30), at)], at)!;
        Assert.Equal("Waiting for its task \"Look at it\" at 14:05", once.Line(at));
        Assert.False(once.Monitors);
    }

    [Fact]
    public void OnlyAOneTimeTaskOfTheNextTwoHoursIsAWait()
    {
        Assert.True(Waits.IsOneTime(Once("a", 30), Now.AddHours(2), Now));
        // Due already, and not taken yet.
        Assert.True(Waits.IsOneTime(Once("a", 30), Now.AddMinutes(-1), Now));
        Assert.False(Waits.IsOneTime(Once("a", 30), Now.AddMinutes(121), Now));
        Assert.False(Waits.IsOneTime(Once("a", 30), null, Now));
        Assert.False(Waits.IsOneTime(Once("a", 30, ""), Now.AddMinutes(30), Now));
        Assert.False(Waits.IsOneTime(Once("a", 30) with { Status = "PAUSED" }, Now.AddMinutes(30), Now));
        Assert.False(Waits.IsOneTime(Once("a", 30) with { Kind = "new_chat" }, Now.AddMinutes(30), Now));
    }

    // ---------- the shell ----------

    [Fact]
    public void OneLookTellsEveryThreadThatWaitsOnce() => WpfThread.Run(() =>
    {
        Save(Fields("w1", "a", "Merge it."), Fields("w2", "a2"));
        var (looked, answer) = (0, Going);
        var shell = Shell(() =>
        {
            looked++;
            return answer;
        });
        shell.TickWaits(Now);
        shell.TickWaits(Now.AddSeconds(20));
        Assert.Equal(1, looked);
        Assert.Empty(shell.RunsFor("a"));
        answer = Ended;
        shell.TickWaits(Now.AddSeconds(60));
        Assert.Equal(2, looked);
        var run = Assert.Single(shell.RunsFor("a"));
        Assert.Equal($"[Reframe: your wait for {What} is over (w1)]\n{Passed}\n\nMerge it.", run.Text);
        Assert.Single(shell.RunsFor("a2"));
        // It waits to be given: nothing looks again, and the thread still waits.
        shell.TickWaits(Now.AddHours(1));
        Assert.Equal(2, looked);
        Assert.NotNull(shell.WaitOf("a"));
        shell.Finish(run, true, "delivered");
        Assert.Equal((false, true), (Kept("w1"), Kept("w2")));
        Assert.Null(shell.WaitOf("a"));
        shell.TickWaits(Now.AddHours(2));
        Assert.Equal(2, looked);
        Assert.Empty(shell.RunsFor("a"));
    });

    [Fact]
    public void LooksThatFailAreToldOnceAndTheWaitGoesOn() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var answer = Failed;
        var shell = Shell(() => answer);
        for (var n = 1; n < Waits.FailuresTold; n++) shell.TickWaits(Now.AddHours(5 * n));
        Assert.Empty(shell.RunsFor("a"));
        shell.TickWaits(Now.AddHours(30));
        shell.TickWaits(Now.AddHours(35));
        var told = Assert.Single(shell.RunsFor("a"));
        Assert.Equal(Waits.FailingText(Wait("w", "a"), Failed.Text), told.Text);
        // Also not after a restart.
        shell = Shell(() => answer);
        for (var n = 1; n < 8; n++) shell.TickWaits(Now.AddHours(40 + 5 * n));
        Assert.Empty(shell.RunsFor("a"));
        answer = Ended;
        shell.TickWaits(Now.AddHours(90));
        Assert.Contains(Passed, Assert.Single(shell.RunsFor("a")).Text);
    });

    [Fact]
    public void AFailedLookIsMadeLater() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var looked = 0;
        var shell = Shell(() =>
        {
            looked++;
            return Failed;
        });
        shell.TickWaits(Now);
        shell.TickWaits(Now.AddSeconds(119));
        Assert.Equal(1, looked);
        shell.TickWaits(Now.AddSeconds(120));
        Assert.Equal(2, looked);
    });

    [Fact]
    public void ALongWaitIsToldOnce() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a", minutesAgo: 10));
        var shell = Shell();
        shell.TickWaits(Now.AddMinutes(49));
        Assert.Empty(shell.RunsFor("a"));
        shell.TickWaits(Now.AddMinutes(51));
        shell.TickWaits(Now.AddMinutes(60));
        Assert.Equal(Waits.LongText(Wait("w", "a")), Assert.Single(shell.RunsFor("a")).Text);
        Assert.True(Kept("w"));
    });

    [Fact]
    public void ATargetThatIsGoneEndsTheWait() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var shell = Shell(() => new(WaitState.Gone, "GitHub does not have a run 7 in o/r, or this login may not read it."));
        shell.TickWaits(Now);
        var run = Assert.Single(shell.RunsFor("a"));
        Assert.Contains("How it ended is not known. GitHub does not have a run 7", run.Text);
        shell.Finish(run, true, "delivered");
        Assert.False(Kept("w"));
    });

    [Fact]
    public void ARestartLooksAtOnceAndGivesAResultOnce() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var looked = 0;
        Shell().TickWaits(Now);
        var shell = Shell(() =>
        {
            looked++;
            return Ended;
        });
        shell.RestoreWatchWakes();
        shell.TickWaits(Now.AddSeconds(1));
        Assert.Equal(1, looked);
        var text = Assert.Single(shell.RunsFor("a")).Text;
        // Stopped before it was given.
        shell.KeepPendingMessages();
        Assert.Empty(shell.RunsFor("a"));
        shell = Shell(() =>
        {
            looked++;
            return Ended;
        });
        shell.RestoreWatchWakes();
        shell.TickWaits(Now.AddMinutes(5));
        Assert.Equal(1, looked);
        var again = Assert.Single(shell.RunsFor("a"));
        Assert.Equal(text, again.Text);
        shell.Finish(again, true, "delivered");
        // And after it was given.
        shell = Shell(() => Ended);
        shell.RestoreWatchWakes();
        shell.TickWaits(Now.AddMinutes(10));
        Assert.Empty(shell.RunsFor("a"));
    });

    [Fact]
    public void APausedThreadGetsTheResultAfterContinue() => WpfThread.Run(() =>
    {
        Save(Fields("w", "c", minutesAgo: 100));
        var answer = Going;
        var shell = Shell(() => answer);
        shell.SetPaused("c", true, "Pause");
        shell.TickWaits(Now);
        // Not told that it takes long: it would be old by the time it is read.
        Assert.Empty(shell.RunsFor("c"));
        answer = Ended;
        shell.TickWaits(Now.AddMinutes(1));
        Assert.Equal("paused", Assert.Single(shell.RunsFor("c")).WaitedFor);
        Assert.True(Kept("w"));
    });

    [Fact]
    public void AResultThatCannotBeGivenIsTriedAgainAndThenEnds() => WpfThread.Run(() =>
    {
        Save(Fields("w", "b"));
        var looked = 0;
        // Its thread has ended, and there is no window to resume it in.
        var shell = Shell(() =>
        {
            looked++;
            return Ended;
        });
        for (var n = 0; n < 4; n++)
        {
            shell.TickWaits(Now.AddHours(n * 5));
            Assert.True(Kept("w"));
            Assert.Equal([Passed], Watches.ReadState(ShellController.TasksDir, "w")!.Pending!);
        }
        shell.TickWaits(Now.AddHours(20));
        Assert.False(Kept("w"));
        Assert.Equal(1, looked);
        Assert.Null(shell.WaitOf("b"));
    });

    [Fact]
    public void ADeletedWaitOrThreadLeavesNothing() => WpfThread.Run(() =>
    {
        Save(Fields("w1", "a"), Fields("w2", "a2"));
        var shell = Shell(() => Ended);
        shell.TickWaits(Now);
        shell.StopWaits(shell.WaitsFor("a"));
        Assert.False(Kept("w1"));
        Assert.Empty(shell.RunsFor("a"));
        Assert.Null(shell.WaitOf("a"));
        shell.State.Sessions.Remove("a2");
        shell.TickWaits(Now.AddSeconds(20));
        Assert.False(Kept("w2"));
        Assert.Empty(shell.RunsFor("a2"));
    });

    [Fact]
    public void ARunStartedAgainIsWaitedForAnew() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var answer = Ended;
        var shell = Shell(() => answer);
        shell.TickWaits(Now);
        var run = Assert.Single(shell.RunsFor("a"));
        // The thread has set up the same wait again before Reframe noted that it took the result.
        SetAgain("w", "a", Now.AddSeconds(30));
        shell.Finish(run, true, "delivered");
        Assert.True(Kept("w"));
        // A look begun before that is about the run as it was.
        shell.TickWaits(Now.AddSeconds(20));
        Assert.Empty(shell.RunsFor("a"));
        shell.TickWaits(Now.AddMinutes(5));
        Assert.Single(shell.RunsFor("a"));
    });

    [Fact]
    public void AResultOfBeforeIsNotTakenForTheWaitSetUpAgain() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a", "Fix it."));
        const string Broke = "The GitHub run \"CI\" of o/r failed after 2 min";
        var shell = Shell(() => new(WaitState.Ended, Broke));
        shell.TickWaits(Now);
        Assert.Contains(Broke, Assert.Single(shell.RunsFor("a")).Text);
        // The run was started again and is waited for again; Reframe stops before it has read that.
        SetAgain("w", "a", Now.AddSeconds(30), "Merge it.");
        shell.KeepPendingMessages();
        var answer = Going;
        shell = Shell(() => answer);
        shell.RestoreWatchWakes();
        shell.TickWaits(Now.AddMinutes(1));
        Assert.Empty(shell.RunsFor("a"));
        Assert.True(Kept("w"));
        answer = Ended;
        shell.TickWaits(Now.AddMinutes(3));
        var run = Assert.Single(shell.RunsFor("a"));
        Assert.Equal($"[Reframe: your wait for {What} is over (w)]\n{Passed}\n\nMerge it.", run.Text);
        shell.Finish(run, true, "delivered");
        Assert.False(Kept("w"));
    });

    [Fact]
    public void AKeptResultIsForTheWaitAsItWasSetUpThen() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        // Kept with its task at a stop, and only then set up again.
        var shell = Shell(() => Ended);
        shell.TickWaits(Now);
        shell.KeepPendingMessages();
        Assert.Equal([Passed], Watches.ReadState(ShellController.TasksDir, "w")!.Pending!);
        SetAgain("w", "a", Now.AddSeconds(30));
        shell = Shell();
        shell.RestoreWatchWakes();
        Assert.Empty(shell.RunsFor("a"));
        Assert.True(Kept("w"));
    });

    [Fact]
    public void AWaitSetUpAgainWhileItsEndIsBeingDeletedStays() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var again = Fields("w", "a", "Merge it.");
        again["updated_at"] = Now.AddSeconds(30).ToUnixTimeMilliseconds();
        var shell = Shell(() => Ended);
        shell.TickWaits(Now);
        var run = Assert.Single(shell.RunsFor("a"));
        // A host changes the wait: it has the lock before the shell wants to delete it, and saves before it lets go.
        var held = TasksLock.Hold(ShellController.TasksDir);
        var host = Task.Run(() =>
        {
            File.WriteAllText(Path.Combine(ShellController.TasksDir, "w", ScheduledTasks.FileName), ScheduledTasks.WriteToml(again));
            held.Dispose();
        });
        shell.Finish(run, true, "delivered");
        host.Wait();
        shell.TickWaits(Now.AddSeconds(20));
        Assert.Equal("Merge it.", ScheduledTasks.Read(ShellController.TasksDir, "w")!.Prompt);
    });

    [Fact]
    public void AWaitThatCannotBeDeletedYetIsNotToldAgain() => WpfThread.Run(() =>
    {
        var file = Path.Combine(ShellController.TasksDir, "w", ScheduledTasks.FileName);
        foreach (var taken in new[] { true, false })
        {
            Save(Fields("w", "a"));
            var shell = Shell(() => Ended);
            shell.TickWaits(Now);
            var run = Assert.Single(shell.RunsFor("a"));
            // The lock stays taken, or the file cannot be read: neither lets it be deleted.
            var saved = File.ReadAllText(file);
            var held = taken ? TasksLock.Hold(ShellController.TasksDir) : null;
            if (!taken) File.WriteAllText(file, "no task");
            shell.Finish(run, true, "delivered");
            Assert.Equal(taken ? saved : "no task", File.ReadAllText(file));
            Assert.Null(shell.WaitOf("a"));
            held?.Dispose();
            File.WriteAllText(file, saved);
            if (taken)
            {
                // Before the retry it is deleted, and a one-time task of the same thread has its id and a queued run: both stay.
                ScheduledTasks.Delete(ShellController.TasksDir, ScheduledTasks.Read(ShellController.TasksDir, "w")!);
                var other = Ordinary("w", "a");
                other["created_at"] = other["updated_at"] = Now.ToUnixTimeMilliseconds();
                Save(other);
                shell.ReloadTasks();
                shell.RunTaskNow(shell.ScheduledTasksList.Single());
                var its = Assert.Single(shell.RunsFor("a"));
                shell.TickWaits(Now.AddMinutes(5));
                Assert.Same(its, Assert.Single(shell.RunsFor("a")));
                Assert.False(its.Superseded);
                Assert.True(Kept("w"));
                Clear();
                continue;
            }
            shell.TickWaits(Now.AddMinutes(5));
            Assert.False(Kept("w"));
            Assert.Empty(shell.RunsFor("a"));
        }
    });

    /// <summary>The clock was set back by an hour: the number in its id is ahead, its times are not (#1107).</summary>
    [Fact]
    public void AResultIsGivenWhenTheNumbersOfTheIdsAreAheadOfTheClock() => WpfThread.Run(() =>
    {
        var file = ShellController.TasksDir + ".lock";
        try
        {
            File.WriteAllText(file, $"{Now.AddHours(1).ToUnixTimeMilliseconds()}");
            var chosen = Fields("", "a", minutesAgo: 0);
            var fields = ScheduledTasks.Create(ShellController.TasksDir, "a", chosen, Now.ToUnixTimeMilliseconds());
            // As the host's monitor saves it.
            foreach (var key in new[] { "wait_for", "wait_what", "tell_after" }) fields[key] = chosen[key];
            Save(fields);
            var shell = Shell(() => Ended);
            shell.TickWaits(Now.AddMinutes(1));
            Assert.Contains(Passed, Assert.Single(shell.RunsFor("a")).Text);
        }
        finally
        {
            File.Delete(file);
        }
    });

    [Fact]
    public void AWaitSetUpAgainBeforeTheOldOneIsDeletedIsAnotherOne() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        var looked = 0;
        var answer = Ended;
        var shell = Shell(() =>
        {
            looked++;
            return answer;
        });
        shell.TickWaits(Now);
        using (TasksLock.Hold(ShellController.TasksDir)) shell.Finish(Assert.Single(shell.RunsFor("a")), true, "delivered");
        Assert.Null(shell.WaitOf("a"));
        SetAgain("w", "a", Now.AddSeconds(5));
        answer = Going;
        using (TasksLock.Hold(ShellController.TasksDir))
        {
            // The old one still cannot be cleaned up.
            shell.ReloadTasks();
            Assert.NotNull(shell.WaitOf("a"));
            shell.TickWaits(Now.AddMinutes(5));
            Assert.Equal(2, looked);
            Assert.NotNull(shell.WaitOf("a"));
        }
        shell.TickWaits(Now.AddMinutes(10));
        Assert.True(Kept("w"));
        Assert.NotNull(shell.WaitOf("a"));
        answer = Ended;
        shell.TickWaits(Now.AddMinutes(15));
        Assert.Contains(Passed, Assert.Single(shell.RunsFor("a")).Text);
    });

    [Fact]
    public void ANoteThatItGoesOnIsDroppedWithItsWait() => WpfThread.Run(() =>
    {
        const string Other = "from another thread";
        foreach (var end in new[] { "stopped", "set again", "ended", "stopped after a restart" })
        {
            Clear();
            Save(Fields("w", "a", minutesAgo: 100));
            var answer = Going;
            var shell = Shell(() => answer);
            shell.WakeRun(new HeldMessage("a", "A", "", "B", Other, Now.ToUnixTimeMilliseconds()), resume: true);
            shell.TickWaits(Now);
            Assert.Equal([Other, Waits.LongText(Wait("w", "a"))], shell.RunsFor("a").Select(r => r.Text).Order(StringComparer.Ordinal).Reverse());
            switch (end)
            {
                case "stopped":
                    shell.StopWaits(shell.WaitsFor("a"));
                    break;
                case "set again":
                    SetAgain("w", "a", Now.AddSeconds(5));
                    shell.ReloadTasks();
                    break;
                case "ended":
                    answer = Ended;
                    shell.TickWaits(Now.AddMinutes(1));
                    break;
                default:
                    shell.KeepPendingMessages();
                    ScheduledTasks.Delete(ShellController.TasksDir, ScheduledTasks.Read(ShellController.TasksDir, "w")!);
                    Assert.Equal(2, HeldMessages.Load(Path.Combine(ShellController.MessagesDir, "held.json")).Count);
                    shell = Shell();
                    shell.DeliverHeld(Now);
                    break;
            }
            var left = shell.RunsFor("a").Select(r => r.Text).ToList();
            Assert.Contains(Other, left);
            Assert.DoesNotContain(left, text => text.Contains("still runs"));
            Assert.Equal(end == "ended" ? 2 : 1, left.Count);
        }
    });

    [Fact]
    public void AWaitStaysWithTheThreadThatSetItUp() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"));
        Save(Ordinary("t", "a"));
        var shell = Shell(() => Ended);
        shell.TickWaits(Now);
        Assert.Equal("t", Assert.Single(shell.MovableTasks("a")).Id);
        shell.MoveTasks(shell.WaitsFor("a"), "a2");
        Assert.Equal("a", ScheduledTasks.Read(ShellController.TasksDir, "w")!.TargetThreadId);
        Assert.Contains(Passed, Assert.Single(shell.RunsFor("a")).Text);
    });

    // ---------- what the user does to a task in the window ----------

    /// <summary>A task that is no wait, and runs once.</summary>
    static Dictionary<string, object> Ordinary(string id, string thread)
    {
        var task = Fields(id, thread, "Look.", rrule: "FREQ=MINUTELY;INTERVAL=5;COUNT=1");
        foreach (var key in new[] { "wait_for", "wait_what", "tell_after" }) task.Remove(key);
        return task;
    }

    [Fact]
    public void AnActionOnATaskThatIsAnotherOneByNowChangesNothing() => WpfThread.Run(() =>
    {
        Save(Fields("w", "a"), Ordinary("t", "a"));
        var shell = Shell(() => Ended);
        var refused = new List<string>();
        shell.ActionRefused = (title, _) => refused.Add(title);
        // Shown, and chosen only once both ids belong to waits of another thread, with their results queued.
        var (wait, task) = (shell.WaitsFor("a"), shell.MovableTasks("a").Single());
        SetAgain("w", "a2", Now.AddMinutes(-5), "Merge it.");
        SetAgain("t", "a2", Now.AddMinutes(-5), "Merge it.");
        shell.ReloadTasks();
        shell.TickWaits(Now);
        var queued = shell.RunsFor("a2");
        Assert.Equal(2, queued.Count);
        shell.StopWaits(wait);
        shell.MoveTasks([task], "c");
        shell.ChangeTask(task, new Dictionary<string, object> { ["prompt"] = "Mine." });
        shell.SetTaskStatus(task, false);
        shell.RunTaskNow(task);
        shell.DeleteTask(task);
        Assert.Equal(["Not stopped", "Not moved", "Not changed", "Not paused", "Not run", "Not deleted"], refused.Select(r => r.Split(':')[0]));
        foreach (var id in new[] { "w", "t" })
            Assert.Equal(("a2", "Merge it.", true), ScheduledTasks.Read(ShellController.TasksDir, id) is { } now ? (now.TargetThreadId, now.Prompt, now.Active) : default);
        Assert.Equal(queued, shell.RunsFor("a2"));
        Assert.All(queued, run => Assert.False(run.Superseded));
    });

    [Fact]
    public void ATaskThatCouldNotBeChangedKeepsItsQueuedRun() => WpfThread.Run(() =>
    {
        foreach (var move in new[] { false, true })
        {
            Clear();
            Save(Ordinary("t", "a"));
            var shell = Shell();
            var refused = new List<string>();
            shell.ActionRefused = (title, _) => refused.Add(title);
            void Act()
            {
                var task = shell.ScheduledTasksList.Single();
                if (move) shell.MoveTasks([task], "a2");
                else shell.DeleteTask(task);
            }
            shell.RunTaskNow(shell.ScheduledTasksList.Single());
            var run = Assert.Single(shell.RunsFor("a"));
            using (TasksLock.Hold(ShellController.TasksDir)) Act();
            Assert.Single(refused);
            Assert.Same(run, Assert.Single(shell.RunsFor("a")));
            Assert.False(run.Superseded);
            shell.Finish(run, true, "delivered");
            Assert.Equal("delivered", ScheduledTasks.ReadRuns(ShellController.TasksDir, "t").LastResult);
            // Without the lock taken, the task goes and its queued run with it.
            shell.RunTaskNow(shell.ScheduledTasksList.Single());
            Act();
            Assert.Single(refused);
            Assert.Empty(shell.RunsFor("a"));
            Assert.Equal(move ? "a2" : null, ScheduledTasks.Read(ShellController.TasksDir, "t")?.TargetThreadId);
        }
    });

    /// <summary>The same as a watch. Its source is not one Reframe knows, so a look fails at once, without a command.</summary>
    static Dictionary<string, object> Watch(string id, string thread, string source = "none:x")
    {
        var watch = Ordinary(id, thread);
        watch["watch_source"] = source;
        return watch;
    }

    [Fact]
    public void ATaskChangedOrDeletedSinceItWasReadIsNotStarted() => WpfThread.Run(() =>
    {
        var runs = Path.Combine(ShellController.TasksDir, "t", ScheduledTasks.RunsFile);
        foreach (var make in new[] { Ordinary, (string id, string thread) => Watch(id, thread) })
            foreach (var changed in new[] { false, true })
            {
                Clear();
                var fields = make("t", "a");
                // Due since five minutes ago.
                fields["rrule"] = "FREQ=MINUTELY;INTERVAL=5";
                Save(fields);
                var shell = Shell();
                var refused = new List<string>();
                shell.ActionRefused = (title, _) => refused.Add(title);
                var seen = shell.ScheduledTasksList.Single();
                if (changed)
                {
                    fields["updated_at"] = Now.ToUnixTimeMilliseconds();
                    Save(fields);
                }
                else ScheduledTasks.Delete(ShellController.TasksDir, seen);
                // The scheduler skips it without a word; the user is told.
                shell.StartDue(Now);
                Assert.Empty(refused);
                shell.RunTaskNow(seen);
                Assert.Single(refused);
                Assert.False(File.Exists(runs));
                Assert.Empty(shell.RunsFor("a"));
                // The next tick has it as it is now.
                shell.StartDue(Now);
                Assert.Equal(changed, File.Exists(runs));
            }
        // A look that could not be noted has not begun: the watch can be checked again.
        Clear();
        Save(Watch("t", "a"));
        var other = Shell();
        var told = new List<string>();
        other.ActionRefused = (title, _) => told.Add(title);
        Directory.CreateDirectory(runs);
        other.RunTaskNow(other.ScheduledTasksList.Single());
        Assert.StartsWith("Not checked", Assert.Single(told));
        Directory.Delete(runs);
        other.RunTaskNow(other.ScheduledTasksList.Single());
        Assert.Single(told);
        Assert.StartsWith("source error", ScheduledTasks.ReadRuns(ShellController.TasksDir, "t").LastResult);
    });

    [Fact]
    public void ATaskThatCannotBeReadIsStartedOnceItCan() => WpfThread.Run(() =>
    {
        foreach (var (id, thread) in new[] { ("t", "a"), ("u", "a2") })
        {
            var fields = Ordinary(id, thread);
            fields["rrule"] = "FREQ=MINUTELY;INTERVAL=5";
            Save(fields);
        }
        var shell = Shell();
        using (new FileStream(Path.Combine(ShellController.TasksDir, "t", ScheduledTasks.FileName), FileMode.Open, FileAccess.Read, FileShare.None))
        {
            shell.StartDue(Now);
            Assert.Empty(shell.RunsFor("a"));
            Assert.Single(shell.RunsFor("a2"));
            // As the folder's watcher does it, for another task's change.
            shell.ReloadTasks();
        }
        // Nothing was written, so nothing tells that it can be read again.
        shell.StartDue(Now);
        var run = Assert.Single(shell.RunsFor("a"));
        shell.StartDue(Now);
        Assert.Same(run, Assert.Single(shell.RunsFor("a")));
        Assert.Equal(1, ScheduledTasks.ReadRuns(ShellController.TasksDir, "t").Runs);
    });

    static void Found(ShellController shell, ShellController.WatchLook look) =>
        shell.WatchSucceeded(look, [new("v2", "v2 new")], truncated: false, newOnly: false, baselineNone: true);

    static void AssertNothingNoted(ShellController shell)
    {
        Assert.Empty(shell.RunsFor("a"));
        Assert.Empty(shell.RunsFor("a2"));
        Assert.Null(Watches.ReadState(ShellController.TasksDir, "t"));
        Assert.Equal(new TaskRuns(null, 0, null, null), ScheduledTasks.ReadRuns(ShellController.TasksDir, "t"));
    }

    [Fact]
    public void ALateAnswerCountsOnlyForWhatItsLookWasStartedWith() => WpfThread.Run(() =>
    {
        foreach (var (field, value) in new[] { ("watch_source", ""), ("watch_source", "github-tags:o/r"), ("target_thread_id", "a2"), ("folder", ""), ("prompt", "Look again.") })
        {
            Clear();
            Save(Watch("t", "a", "github-releases:o/r"));
            var shell = Shell();
            var look = shell.LookOf(shell.ScheduledTasksList.Single());
            if (field == "folder") shell.State.Sessions["a"].Cwd = Path.GetTempPath();
            else shell.ChangeTask(look.Task, new Dictionary<string, object> { [field] = value });
            shell.WatchFailed(look, "source error: x");
            Assert.Equal(field == "prompt", Watches.ReadState(ShellController.TasksDir, "t") is not null);
            Found(shell, look);
            if (field == "prompt")
            {
                Assert.Equal(value, Assert.Single(shell.RunsFor("a")).Task.Prompt);
                continue;
            }
            AssertNothingNoted(shell);
            if (field != "target_thread_id") continue;
            // A look of the thread that has it now.
            Found(shell, shell.LookOf(shell.ScheduledTasksList.Single()));
            Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a2")).WatchItems!);
        }
    });

    [Fact]
    public void ALookIsNotedInOneHoldOfTheLock() => WpfThread.Run(() =>
    {
        var fields = Watch("t", "a", "github-releases:o/r");
        Save(fields);
        var shell = Shell();
        var look = shell.LookOf(shell.ScheduledTasksList.Single());
        using (TasksLock.Hold(ShellController.TasksDir)) Found(shell, look);
        AssertNothingNoted(shell);
        // A host is at an edit as the answer comes: the answer waits for it, and is one of before it then.
        using var begun = new ManualResetEventSlim();
        var edit = Task.Run(() =>
        {
            using var held = TasksLock.Hold(ShellController.TasksDir);
            begun.Set();
            Thread.Sleep(100);
            File.WriteAllText(Path.Combine(ShellController.TasksDir, "t", ScheduledTasks.FileName), ScheduledTasks.WriteToml(Watch("t", "a", "github-tags:o/r")));
        });
        begun.Wait();
        Found(shell, look);
        edit.GetAwaiter().GetResult();
        AssertNothingNoted(shell);
        // Nothing was noted as seen: the next look finds it.
        Save(fields);
        Found(shell, look);
        Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a")).WatchItems!);
        Assert.Equal(1, ScheduledTasks.ReadRuns(ShellController.TasksDir, "t").Runs);
    });

    [Fact]
    public void ATaskEditedIntoAWatchKeepsItsQueuedRun() => WpfThread.Run(() =>
    {
        Save(Ordinary("t", "a"));
        var shell = Shell();
        shell.RunTaskNow(shell.ScheduledTasksList.Single());
        var run = Assert.Single(shell.RunsFor("a"));
        shell.ChangeTask(shell.ScheduledTasksList.Single(), new Dictionary<string, object> { ["watch_source"] = "github-releases:o/r" });
        void Look(params string[] found) => shell.WatchSucceeded(shell.LookOf(shell.ScheduledTasksList.Single()),
            [.. found.Select(v => new KeyValuePair<string, string>(v, $"{v} new"))], truncated: false, newOnly: false, baselineNone: false);
        // The first look saves its baseline; one that would wake leaves what it found for the next.
        foreach (var found in new string[][] { ["v1"], ["v1", "v2"] })
        {
            Look(found);
            Assert.Same(run, Assert.Single(shell.RunsFor("a")));
            Assert.Null(run.WatchItems);
            Assert.Equal(["v1"], Watches.ReadState(ShellController.TasksDir, "t")!.Items.Keys);
        }
        shell.Finish(run, true, "delivered");
        Look("v1", "v2");
        Assert.Equal(["v2 new"], Assert.Single(shell.RunsFor("a")).WatchItems!);
    });

    [Fact]
    public void AWorkerThatWaitsTakesAPlace() => WpfThread.Run(() =>
    {
        var shell = Shell();
        shell.Fixture!.Statuses["a2"] = "busy";
        foreach (var id in new[] { "a2", "b", "c" })
        {
            shell.State.Sessions[id].Role = "worker";
            shell.State.Sessions[id].OpenedBy = "a";
        }
        string? Refusal() => ThreadLimits.WorkerRefusal("a", shell.State.Sessions, shell.Works, ["starting"]);
        Assert.Null(Refusal());
        // Ready (c) or ended (b), it goes on by itself.
        foreach (var task in new[] { Wait("w", "c"), Wait("w", "b"), Once("c", 30) })
        {
            shell.SetCapturedTasks([task]);
            Assert.Contains("at most 3", Refusal());
        }
    });

    [Fact]
    public void AnOpenerIsNotEndedWhileItsEndedThreadWaits() => WpfThread.Run(() =>
    {
        var shell = Shell();
        shell.State.Sessions["b"].ReportWaits = [new ReportWait { Started = true }];
        Assert.False(shell.StillExpects("a", shell.State.Sessions["a"]));
        shell.SetCapturedTasks([Wait("w", "b")]);
        Assert.True(shell.StillExpects("a", shell.State.Sessions["a"]));
        shell.State.Sessions["b"].ReportWaits = null;
        Assert.False(shell.StillExpects("a", shell.State.Sessions["a"]));
    });

    [Fact]
    public void TheClockTakesThePlaceOfTheTickOnly() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Assert.Equal("idle", shell.DisplayStatusOf("c"));
        shell.SetCapturedTasks([Wait("w", "c"), Wait("v", "a"), Wait("u", "b")]);
        Assert.Equal(("scheduled", "waiting", "ended"), (shell.DisplayStatusOf("c"), shell.DisplayStatusOf("a"), shell.DisplayStatusOf("b")));
        Assert.StartsWith($"Waiting for {What}, since ", shell.BackgroundTextOf("c")!.Value.Text);
        Assert.StartsWith($"Waiting for {What}, since ", shell.BackgroundTextOf("b")!.Value.Text);
        Assert.Null(shell.WakeupOf("c"));
        shell.Fixture!.Statuses["c"] = "busy";
        Assert.Equal("busy", shell.DisplayStatusOf("c"));
        Assert.Null(shell.BackgroundTextOf("c"));
        shell.Fixture.Statuses["c"] = "idle";
        // It says so wherever its status is told, beside a pause too.
        shell.SetPaused("c", true, "Pause");
        Assert.Matches(@"\(Paused since [^,]+, Waiting for the GitHub run", shell.StateOf(shell.State.Sessions["c"]));
        shell.SetPaused("c", false, "the user sent a prompt in it");
        shell.SetCapturedTasks([]);
        Assert.Equal("idle", shell.DisplayStatusOf("c"));
        shell.SetCapturedTasks([Once("c", 30)]);
        Assert.Equal("scheduled", shell.DisplayStatusOf("c"));
        shell.SetCapturedTasks([Once("c", 180)]);
        Assert.Equal("idle", shell.DisplayStatusOf("c"));
    });

    [Fact]
    public void TheOpenerIsToldOfAStopOnlyWhenNothingIsWaitedFor() => WpfThread.Run(() =>
    {
        var shell = Shell();
        var record = shell.State.Sessions["b"];
        void Stop()
        {
            var passing = shell.PassLastTurnAsync("b", 0, restored: true);
            WpfThread.Until(() => passing.IsCompleted);
        }
        foreach (var task in new[] { Wait("w", "b"), Once("b", 30) })
        {
            record.ReportWaits = [new ReportWait { Started = true, StoppedAt = Now.ToUnixTimeMilliseconds() }];
            shell.SetCapturedTasks([task]);
            Stop();
            Assert.Single(record.ReportWaits!);
            Assert.Empty(shell.RunsFor("a"));
        }
        shell.SetCapturedTasks([]);
        Stop();
        Assert.Null(record.ReportWaits);
        Assert.Contains("stopped without sending you a report", Assert.Single(shell.RunsFor("a")).Text);
    });

    // ---------- where it is shown ----------

    [Fact]
    public void TheMenuEndsAWait()
    {
        var record = Shell().State.Sessions["c"];
        List<MenuSpec> Menu(bool waits) => ContextMenus.ChatActions(new ChatMenuContext(ListItemKind.App, record, "k", false, true, false, true, Waits: waits));
        Assert.Contains(Menu(true), item => item is { Label: "Stop waiting", Action: "stopWaiting" });
        Assert.DoesNotContain(Menu(false), item => item.Action == "stopWaiting");
    }

    [Fact]
    public void TheStripOfThreadsAtWorkHasTheOneThatWaits() => WpfThread.Run(() =>
    {
        var shell = Shell();
        shell.State.Sessions["c"].OpenedBy = "a";
        List<WorkingThread> Strip() => WorkingThreads.Select("a", shell.State.Sessions, shell.DisplayStatusOf, shell.WorkOf, shell.ListedAtWork);
        Assert.Empty(Strip());
        shell.SetCapturedTasks([Wait("w", "c")]);
        var row = Assert.Single(Strip());
        Assert.Equal(("c", "Waiting", $"for {What}"), (row.Id, WorkingThreads.StatusWord(row.Status), row.BackgroundLabel));
        // Beside work of its own, both are told, with the same sign as in its row and tile.
        shell.Fixture!.Statuses["c"] = "background";
        shell.Fixture.Work["c"] = [new RunningWork("1", RunningKind.Shell, "npm run e2e", null, Now.AddMinutes(-3), null, null)];
        row = Assert.Single(Strip());
        Assert.Equal(("scheduled", $"for {What} · npm run e2e"), (row.Status, row.BackgroundLabel));
        Assert.Equal(row.Status, shell.DisplayStatusOf("c"));
        var (text, tip) = shell.BackgroundTextOf("c")!.Value;
        foreach (var shown in new[] { text, tip })
        {
            Assert.StartsWith($"Waiting for {What}, since ", shown);
            Assert.Contains("npm run e2e", shown);
        }
        // An ended one is among them with the sign of an ended thread.
        shell.SetCapturedTasks([Wait("w", "b")]);
        shell.Fixture.Statuses["c"] = "idle";
        row = Assert.Single(Strip());
        Assert.Equal(("b", "ended", $"waiting for {What}"), (row.Id, row.Status, row.BackgroundLabel));
    });
}
