using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What waits for a thread, over a restart too: whose words it is, and which task's run.</summary>
public class PendingRunTests
{
    static readonly DateTimeOffset Now = new(2026, 12, 29, 20, 0, 0, TimeSpan.Zero);

    static ScheduledTask Task(string id = "nightly", string target = "a", string prompt = "Look at the builds.", string kind = "heartbeat", long made = 0) =>
        new(id, kind, "Nightly", prompt, "ACTIVE", "FREQ=DAILY", target, "important", made, made, new Dictionary<string, object>());

    static HeldMessage Message(string text, int minutes, bool goesOn = false, bool theirs = false) =>
        new("a", "Worker", "", "Reframe", text, Now.AddMinutes(minutes).ToUnixTimeMilliseconds(), GoesOn: goesOn, Theirs: theirs);

    static PendingRun Waiting(HeldMessage message) => PendingRun.Of(message, false, [], Now);

    /// <summary>As held.json keeps it.</summary>
    static HeldMessage Reload(HeldMessage message)
    {
        var file = Path.Combine(Path.GetTempPath(), $"pending-{Guid.NewGuid():N}", "held.json");
        try
        {
            HeldMessages.Save(file, [message]);
            return Assert.Single(HeldMessages.Load(file));
        }
        finally
        {
            Directory.Delete(Path.GetDirectoryName(file)!, true);
        }
    }

    /// <summary>The user's broadcast waits behind the word to go on, and Reframe restarts meanwhile (#940).</summary>
    [Fact]
    public void The_users_words_stay_theirs_and_leave_the_old_word_to_go_on_out()
    {
        var goOn = Waiting(Message(GeminiTurnErrors.GoOn, 0, goesOn: true));
        var report = Waiting(Message("[message from the Reframe thread \"B\"]\nDone.", 1));
        Assert.Equal([goOn, report], PendingRun.Together([report, goOn]));
        var theirs = Waiting(Reload(Waiting(Message("Do this instead.", 2, theirs: true)).Keep(Now)));
        Assert.True(theirs.Theirs);
        Assert.Equal(["[message from the Reframe thread \"B\"]\nDone.", "Do this instead."], PendingRun.Together([theirs, report, goOn]).Select(r => r.Text));
        Assert.False(Waiting(Reload(report.Keep(Now))).Theirs);
    }

    /// <summary>The Enter of a scheduled run is in, and Reframe stops before anything told (#972).</summary>
    [Fact]
    public void A_tasks_unsure_run_is_that_tasks_run_again_after_a_restart()
    {
        var before = new TaskRuns(Now.AddDays(-1).ToUnixTimeMilliseconds(), 4, "delivered", 5);
        var unsure = new UnsureDelivery(new SentText("[Reframe scheduled task: Nightly (nightly)]\nLook at the builds."), Now, 7);
        var kept = Reload(new PendingRun(Task(), Now) { Before = before, Unsure = unsure }.Keep(Now));
        // Its prompt was changed since: the text is the one that was typed in.
        var run = PendingRun.Of(kept, true, [Task("other"), Task(prompt: "Something new.")], Now.AddMinutes(1));
        Assert.Equal(("nightly", false), (run.Task.Id, run.Gone));
        Assert.Null(run.Wake);
        Assert.Equal(unsure, run.Unsure);
        Assert.Equal(before, run.Before);
        Assert.Equal(unsure.Text.Text, run.Text);
        // Kept a second time, still the same run.
        Assert.Equal("nightly", Reload(run.Keep(Now)).Run!.TaskId);
        // Taken out of the prompt, it waits as that run.
        run.WaitsAgain();
        Assert.Null(run.Unsure);
        Assert.Equal(unsure.Text.Text, run.Text);
    }

    [Fact]
    public void A_run_whose_task_was_deleted_or_moved_is_not_given()
    {
        var kept = new PendingRun(Task(), Now) { Unsure = new UnsureDelivery(new SentText("Look."), Now, 7) }.Keep(Now);
        foreach (var tasks in new ScheduledTask[][] { [], [Task("other")], [Task(target: "b")], [Task(kind: "new_chat")], [Task(made: 7)] }) Assert.True(PendingRun.Of(Reload(kept), true, tasks, Now).Gone);
        // One of before 0.11.0.269 does not say when its task was made.
        Assert.False(PendingRun.Of(kept with { Run = kept.Run! with { Created = null } }, true, [Task(made: 7)], Now).Gone);
        // While Reframe runs: a tool of a thread deletes or moves it. One that cannot be read now is there still.
        var run = new PendingRun(Task(), Now);
        Assert.False(run.Orphaned([Task(prompt: "Something new.")], _ => true));
        // Deleted, and another one made with its id by a host of before 0.11.0.269.
        Assert.True(run.Orphaned([Task(made: 7)], _ => true));
        Assert.False(run.Orphaned([], _ => true));
        Assert.True(run.Orphaned([], _ => false));
        Assert.True(run.Orphaned([Task(target: "b")], _ => true));
        Assert.False(Waiting(Message("Hi", 0)).Orphaned([], _ => false));
    }

    /// <summary>Asked before each key: the run that waits now, and its task as it is on the disk (#972).</summary>
    [Fact]
    public void Only_the_run_that_waits_for_a_task_that_is_there_is_live()
    {
        var run = new PendingRun(Task(), Now);
        var waiting = new Dictionary<string, PendingRun> { ["nightly"] = run };
        bool Live(ScheduledTask? disk, bool there = true) => run.IsLive(waiting, _ => disk, _ => there);
        Assert.True(Live(Task(prompt: "Something new.")));
        // It cannot be read just now.
        Assert.True(Live(null));
        Assert.False(Live(null, there: false));
        Assert.False(Live(Task(target: "b")));
        run.Superseded = true;
        Assert.False(Live(Task()));
        run.Superseded = false;
        // Another run of the same task took its place.
        waiting["nightly"] = new PendingRun(Task(), Now);
        Assert.False(Live(Task()));
        var message = Waiting(Message("Hi", 0));
        waiting[message.Task.Id] = message;
        Assert.True(message.IsLive(waiting, _ => null, _ => false));
    }

    /// <summary>Reframe stops while a run's thread is prepared, and right after its start was sent (#1013).</summary>
    [Fact]
    public void A_stop_gives_a_run_back_only_before_its_thread_is_on_its_way()
    {
        var before = new TaskRuns(Now.AddDays(-1).ToUnixTimeMilliseconds(), 4, "delivered", 5);
        PendingRun Child(List<string>? items = null) => new(Task(kind: "new_chat"), Now) { Before = before, WatchItems = items, Typing = true };
        Assert.Equal(PendingRun.Stop.DueAgain, Child().AtStop);
        Assert.Equal(PendingRun.Stop.Items, Child(["1 one"]).AtStop);
        foreach (var run in new[] { Child(), Child(["1 one"]) })
        {
            run.Committed = true;
            // What the watch finds from then on is not in its prompt.
            run.Found(["2 two"]);
            Assert.Equal(PendingRun.Stop.Given, run.AtStop);
            Assert.Equal(["2 two"], run.Later!);
            // The host has not told yet whether it runs (#1025).
            run.Typing = false;
            run.Found(["3 three"]);
            Assert.Equal(PendingRun.Stop.Given, run.AtStop);
            Assert.Equal(["2 two", "3 three"], run.Later!);
        }
        // The others, as they were.
        Assert.Equal(PendingRun.Stop.Message, Waiting(Message("Hi", 0)).AtStop);
        Assert.Equal(PendingRun.Stop.LookedFor, new PendingRun(Task(), Now) { Before = before, Unsure = new UnsureDelivery(new SentText("Look."), Now, 7) }.AtStop);
        Assert.Equal(PendingRun.Stop.Nothing, new PendingRun(Task(), Now) { Before = before, Superseded = true }.AtStop);
    }

    [Fact]
    public void What_a_watch_finds_while_its_wake_is_looked_for_is_not_lost_with_it()
    {
        var run = new PendingRun(Task(), Now) { WatchItems = ["1 one"] };
        run.Found(["2 two"]);
        Assert.Equal(["1 one", "2 two"], run.WatchItems!);
        run.Unsure = new UnsureDelivery(new SentText(run.Text), Now, 7);
        run = PendingRun.Of(Reload(run.Keep(Now)), true, [Task()], Now);
        run.Found(["3 three"]);
        Assert.Equal(["1 one", "2 two"], run.WatchItems!);
        Assert.Equal(["3 three"], run.Later!);
        Assert.DoesNotContain("3 three", run.Text);
        // Not sent after all: all of it goes in at its next turn.
        run.WaitsAgain();
        Assert.Null(run.Later);
        Assert.Contains("3 three", run.Text);
    }

    /// <summary>At a stop the watch's own file could not be read (#1108).</summary>
    [Fact]
    public void Items_that_cannot_be_saved_with_their_watch_are_kept_with_the_messages()
    {
        // A wake that opens a new thread, too.
        var child = Task(kind: "new_chat");
        var run = PendingRun.Of(Reload(new PendingRun(child, Now) { WatchItems = ["1 one"] }.Keep(Now)), true, [child], Now);
        Assert.False(run.Gone);
        Assert.Equal((PendingRun.Stop.Items, "1 one"), (run.AtStop, Assert.Single(run.WatchItems!)));
        // Found while the wake was looked for: with it, and not in its text.
        run = new PendingRun(Task(), Now) { WatchItems = ["1 one"], Unsure = new UnsureDelivery(new SentText("1 one"), Now, 7) };
        run = PendingRun.Of(Reload(run.Keep(Now, ["2 two"])), true, [Task()], Now);
        Assert.Equal(["2 two"], run.Later!);
        Assert.DoesNotContain("2 two", run.Text);
    }

    [Fact]
    public void A_limit_seen_after_the_users_message_counts_when_that_is_found_out_late()
    {
        var errors = new GeminiTurnErrors();
        errors.Observed("a", Now.AddHours(1), null, Now);
        errors.UserSent("a", Now.AddMinutes(-1));
        Assert.NotNull(errors.LimitedUntil("a", Now));
        errors.UserSent("a", Now.AddMinutes(1));
        Assert.Null(errors.LimitedUntil("a", Now));
    }
}
