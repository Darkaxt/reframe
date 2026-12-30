using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A task's run that opens a thread of its own: what can change while that thread is prepared (#1014).</summary>
public class ChildHandoffTests
{
    static ChildHandoff.Step Ask(bool live = true, bool parent = true, bool stops = false, bool paused = false, string? signedOut = null, DateTimeOffset? limited = null) =>
        ChildHandoff.Ask(live, parent, stops, paused, signedOut, limited).Next;

    /// <summary>The start could not be written, or the host could not start the process: not told as started (#1025). Nor while the host has not said that
    /// it runs, on an open connection too; it is not given again for that (#1026).</summary>
    [Theory]
    [InlineData(false, null, false, false)]
    [InlineData(false, false, false, false)]
    [InlineData(true, false, true, false)]
    [InlineData(true, true, true, true)]
    // It ran, and the connection broke after that.
    [InlineData(true, true, false, true)]
    [InlineData(true, null, true, true)]
    [InlineData(true, null, false, true)]
    public void A_start_is_told_as_what_became_of_it(bool sent, bool? runs, bool open, bool given)
    {
        var told = ChildHandoff.Started(sent, runs, open);
        Assert.Equal(given, told.Given);
        var confirmed = given && runs == true;
        Assert.Equal((confirmed, confirmed), (told.Confirmed, told.Result == "started a new thread"));
        Assert.Equal(given && !confirmed, told.Result.Contains("was sent, but it is not confirmed"));
        var notice = ThreadLimits.NotConfirmed(worker: true, "Worker", told.Result);
        Assert.Contains("read_thread before you open another", notice);
        Assert.DoesNotContain("did not start", notice);
        Assert.DoesNotContain("not got its prompt", notice);
        if (!sent) Assert.Equal("the connection to the host broke as its thread was started", told.Result);
    }

    [Fact]
    public void It_starts_only_as_everything_is_at_that_moment()
    {
        Assert.Equal(ChildHandoff.Step.Go, Ask());
        Assert.Equal(ChildHandoff.Step.Wait, Ask(stops: true));
        Assert.Equal(ChildHandoff.Step.Wait, Ask(paused: true));
        Assert.Equal(ChildHandoff.Step.Wait, Ask(signedOut: "ChatGPT is not signed in"));
        Assert.Equal(ChildHandoff.Step.Wait, Ask(limited: DateTimeOffset.Now.AddHours(1)));
        Assert.Equal(ChildHandoff.Step.Fail, Ask(parent: false, paused: true));
        // A deleted task is not told of anything, and does not wait for anything.
        Assert.Equal(ChildHandoff.Step.Drop, Ask(live: false, parent: false, stops: true, paused: true));
    }

    /// <summary>A tool deletes the task while the thread is planned, and the shell has not read the tasks again.</summary>
    [Fact]
    public void A_task_deleted_during_the_planning_starts_nothing()
    {
        var task = new ScheduledTask("nightly", "new_chat", "Nightly", "Look.", "ACTIVE", "FREQ=DAILY", "a", "important", 0, 0, new Dictionary<string, object>());
        var run = new PendingRun(task, DateTimeOffset.Now);
        var waiting = new Dictionary<string, PendingRun> { ["nightly"] = run };
        var disk = task;
        ChildHandoff.Step Next() => Ask(live: run.IsLive(waiting, _ => disk, _ => disk is not null));
        Assert.Equal(ChildHandoff.Step.Go, Next());
        disk = null;
        Assert.False(run.Superseded);
        Assert.Equal(ChildHandoff.Step.Drop, Next());
    }

    [Fact]
    public void What_was_written_for_a_thread_that_does_not_start_goes_and_nothing_else()
    {
        var root = Directory.CreateTempSubdirectory("reframe-child-").FullName;
        try
        {
            var (id, other) = (Guid.NewGuid().ToString(), Guid.NewGuid().ToString());
            string Write(params string[] path)
            {
                var file = Path.Combine([root, .. path]);
                Directory.CreateDirectory(Path.GetDirectoryName(file)!);
                File.WriteAllText(file, "x");
                return file;
            }
            var settings = Write("hooks", $"{id}.json");
            string?[] files = [Path.Combine(root, "messages", id), settings, Write("hooks", $"{id}-pages.txt"), Write("hooks", $"{id}-agy", ".agents", "hooks.json"), Write("hooks", "shared.json"),
                Write("hooks", $"{other}.json"), null];
            Write("messages", id, "brief.md");
            Write("messages", other, "brief.md");
            Write("hooks", $"{id}-agy", ".agents", "mcp_config.json");
            ChildHandoff.Discard(id, files);
            // Once more: what is gone is no error.
            ChildHandoff.Discard(id, files);
            Assert.Equal(new[] { $"{other}.json", "brief.md", "shared.json" }.Order(), Directory.EnumerateFiles(root, "*", SearchOption.AllDirectories).Select(f => Path.GetFileName(f)!).Order());
            Assert.False(Directory.Exists(Path.Combine(root, "messages", id)));
            Assert.False(Directory.Exists(Path.Combine(root, "hooks", $"{id}-agy")));
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }
}
