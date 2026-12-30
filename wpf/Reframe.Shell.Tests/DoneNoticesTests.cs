using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class DoneNoticesTests
{
    readonly List<TaskCompletionSource> graces = [];
    readonly List<Task> stops = [];
    readonly List<string> shown = [];
    readonly DoneNotices notices;

    public DoneNoticesTests() => notices = new(() =>
    {
        graces.Add(new());
        return graces[^1].Task;
    }, shown.Add);

    void Told(string status, string? notify = null, string id = "t", bool wanted = true)
    {
        var before = graces.Count;
        var told = notices.ToldAsync(new SessionStatus(id, 1, status, null, null, null, notify), () => wanted);
        if (graces.Count > before) stops.Add(told);
        else Assert.True(told.IsCompletedSuccessfully);
    }

    async Task GraceIsOver(int stop)
    {
        graces[stop].TrySetResult();
        await stops[stop];
    }

    async Task EachGraceIsOver()
    {
        for (var stop = 0; stop < stops.Count; stop++) await GraceIsOver(stop);
    }

    // #973
    [Theory]
    [InlineData("queued")]
    [InlineData("queuedBehindError")]
    public async Task A_turn_followed_by_a_queued_message_gives_one_notice(string name)
    {
        var told = JsonNode.Parse(File.ReadAllText(Path.Combine(TokenTestsRoot.Root, "fixtures", "turn-ends", "told.json")))![name]!.AsArray();
        Assert.Equal(2, told.Count(step => (string?)step!["notify"] == "done"));
        foreach (var step in told) Told((string)step!["status"]!, (string?)step["notify"]);
        Assert.Empty(shown);
        await EachGraceIsOver();
        Assert.Equal(["t"], shown);
    }

    [Theory]
    [InlineData("busy")]
    [InlineData("background")]
    [InlineData("waiting")]
    public async Task A_thread_that_went_on_gives_none(string status)
    {
        Told("idle", "done");
        Told(status);
        // Idle again without a stop: interrupted, which the user did.
        Told("idle");
        await EachGraceIsOver();
        Assert.Empty(shown);
    }

    [Fact]
    public async Task Only_the_latest_stop_counts_and_each_thread_by_itself()
    {
        Told("idle", "done");
        Told("idle", "done");
        Told("idle", "done", "other");
        Told("busy", id: "third");
        await GraceIsOver(0);
        Assert.Empty(shown);
        await EachGraceIsOver();
        Assert.Equal(["t", "other"], shown);
        // Its next turn is told as well, also when it ended meanwhile.
        Told("busy");
        Told("idle", "done");
        Told("ended");
        await EachGraceIsOver();
        Assert.Equal(["t", "other", "t"], shown);
    }

    [Fact]
    public async Task A_stop_the_user_saw_gives_none_and_replaces_the_one_before()
    {
        Told("idle", "done");
        Told("idle", "done", wanted: false);
        await EachGraceIsOver();
        Assert.Empty(shown);
    }

    // #998
    [Theory]
    [InlineData(true, true)]
    [InlineData(true, false)]
    [InlineData(false, true)]
    [InlineData(false, false)]
    public async Task Immediate_failure_and_done_take_one_decision_and_a_later_failure_still_shows(bool statusFirst, bool unmuted)
    {
        var immediate = new List<string>();
        var err1 = new TurnFailure("Not authenticated", true, 100);
        var status1 = new SessionStatus("g", 1, "idle", null, null, null, "done", Error: err1);

        void RunStatus(SessionStatus s)
        {
            var before = graces.Count;
            var task = notices.ToldAsync(s, () => unmuted);
            if (graces.Count > before) stops.Add(task);
        }

        if (statusFirst)
        {
            RunStatus(status1);
            notices.ShowNow("g", err1.At, () => unmuted, () => immediate.Add("g:100"));
        }
        else
        {
            notices.ShowNow("g", err1.At, () => unmuted, () => immediate.Add("g:100"));
            RunStatus(status1);
        }
        await EachGraceIsOver();
        Assert.Empty(shown);
        Assert.Equal(unmuted ? ["g:100"] : [], immediate);

        // A later, different failure on the same thread still shows once (even without an intervening busy).
        var err2 = new TurnFailure("500 server error", false, 200);
        var status2 = new SessionStatus("g", 1, "idle", null, null, null, "done", Error: err2);
        RunStatus(status2);
        notices.ShowNow("g", err2.At, () => unmuted, () => immediate.Add("g:200"));
        await EachGraceIsOver();
        Assert.Empty(shown);
        Assert.Equal(unmuted ? ["g:100", "g:200"] : [], immediate);
    }
}
