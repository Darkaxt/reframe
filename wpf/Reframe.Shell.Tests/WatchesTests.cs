using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class WatchesTests
{
    static ScheduledTask MakeTask(string prompt = "", Dictionary<string, object>? fields = null) =>
        new("requests", "heartbeat", "Requests", prompt, "ACTIVE", "FREQ=MINUTELY;INTERVAL=15", "t1", "important", 0, 0, fields ?? new Dictionary<string, object>());

    static Dictionary<string, string> Items(string output) => Watches.ParseItems(output).ToDictionary(i => i.Key, i => i.Value);

    [Fact]
    public void RoundTripsWatchInToml()
    {
        const string text = "version = 1\nid = \"requests\"\nname = \"Requests\"\nprompt = \"\"\nstatus = \"ACTIVE\"\nrrule = \"FREQ=MINUTELY;INTERVAL=15\"\ntarget_thread_id = \"t1\"\nwatch = [\"bash\", \"D:/a b/\\\"x\\\".sh\",]\n";
        var fields = ScheduledTasks.ParseToml(text)!;
        Assert.Equal(["bash", "D:/a b/\"x\".sh"], (List<string>)fields["watch"]);
        var task = ScheduledTasks.FromFields(fields)!;
        Assert.NotNull(task);
        Assert.True(task.IsWatch);
        Assert.Equal(["bash", "D:/a b/\"x\".sh"], task.Watch!);
        var written = ScheduledTasks.WriteToml(fields);
        Assert.Contains("watch = [\"bash\", \"D:/a b/\\\"x\\\".sh\"]\n", written);
        Assert.Equal(["bash", "D:/a b/\"x\".sh"], (List<string>)ScheduledTasks.ParseToml(written)!["watch"]);
        Assert.Empty((List<string>)ScheduledTasks.ParseToml("watch = []")!["watch"]);
        Assert.Null(ScheduledTasks.ParseToml("watch = [\"a\" \"b\"]"));
        Assert.Null(ScheduledTasks.ParseToml("watch = [1]"));
        // Without a watch an empty prompt is still not a task; a source is a watch too.
        fields.Remove("watch");
        Assert.Null(ScheduledTasks.FromFields(fields));
        fields["watch_source"] = "github-issues:o/r";
        Assert.Equal("github-issues:o/r", ScheduledTasks.FromFields(fields)!.WatchSource);
    }

    [Fact]
    public void UpdateRemovesAnEmptiedWatch()
    {
        var dir = Path.Combine(Path.GetTempPath(), $"reframe-watch-{Guid.NewGuid():N}");
        try
        {
            var fields = ScheduledTasks.NewTask(dir, "t1", new Dictionary<string, object>
            {
                ["name"] = "Requests", ["prompt"] = "Look.", ["rrule"] = "FREQ=HOURLY", ["watch"] = new List<string> { "bash", "w.sh" }, ["watch_source"] = "",
            }, 1000);
            Assert.False(fields.ContainsKey("watch_source"));
            ScheduledTasks.Save(dir, fields);
            var task = ScheduledTasks.Load(dir).Single();
            Assert.Equal(["bash", "w.sh"], task.Watch!);
            ScheduledTasks.Update(dir, task, new Dictionary<string, object> { ["watch"] = new List<string>() }, 2000);
            Assert.False(ScheduledTasks.Load(dir).Single().IsWatch);
            Watches.WriteState(dir, task.Id, new WatchState("x", new() { ["#1"] = "#1 a" }, 2));
            Assert.Equal(("x", "#1 a", 2), Watches.ReadState(dir, task.Id) is { } s ? (s.Command, s.Items["#1"], s.Failures) : default);
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void DiffsItems()
    {
        var first = Watches.ParseItems("a 1\n\n  \nb 2\r\nc 3\n");
        Assert.Equal(["a", "b", "c"], first.Select(i => i.Key));
        Assert.Equal("b 2", first[1].Value);
        // Baseline: nothing wakes.
        Assert.Empty(Watches.NewItems(null, first));
        var seen = Items("a 1\nb 2\nc 3");
        // Added and changed wake, removed (c) does not.
        Assert.Equal(["b 22", "d 4"], Watches.NewItems(seen, Watches.ParseItems("a 1\nb 22\nd 4")));
        Assert.Empty(Watches.NewItems(seen, Watches.ParseItems("a 1")));
        // new=only: only new keys.
        Assert.Equal(["d 4"], Watches.NewItems(seen, Watches.ParseItems("a 1\nb 22\nd 4"), newOnly: true));
        // A key twice: the later line.
        Assert.Equal("a 2", Watches.ParseItems("a 1\na 2").Single().Value);
    }

    [Fact]
    public void CapsTheWakeText()
    {
        var lines = Enumerable.Range(1, 23).Select(i => $"#{i} item").ToList();
        var text = Watches.WakeText(MakeTask("Triage them."), lines);
        Assert.StartsWith("[Reframe watch Requests (requests)] new items:\n#1 item\n", text);
        Assert.Contains("\n#20 item\n… and 3 more\n\nTriage them.", text);
        Assert.DoesNotContain("#21 item", text);
        Assert.Equal("[Reframe watch Requests (requests)] new items:\nx 1", Watches.WakeText(MakeTask(), ["x 1"]));
    }

    [Fact]
    public void MergesIntoAWaitingWake()
    {
        Assert.Equal(["a 2", "b 1", "c 1"], Watches.Merge(["a 1", "b 1"], ["a 2", "c 1"]));
    }

    [Fact]
    public void BacksOff()
    {
        var quarter = TimeSpan.FromMinutes(15);
        Assert.Equal(quarter, Watches.Backoff(quarter, 0));
        Assert.Equal(TimeSpan.FromMinutes(30), Watches.Backoff(quarter, 1));
        Assert.Equal(TimeSpan.FromMinutes(60), Watches.Backoff(quarter, 2));
        Assert.Equal(TimeSpan.FromMinutes(120), Watches.Backoff(quarter, 3));
        Assert.Equal(TimeSpan.FromMinutes(120), Watches.Backoff(quarter, 9));
        // At most 4 hours, but never less than the interval itself.
        Assert.Equal(TimeSpan.FromHours(4), Watches.Backoff(TimeSpan.FromHours(1), 3));
        Assert.Equal(TimeSpan.FromHours(6), Watches.Backoff(TimeSpan.FromHours(6), 2));
        Assert.Equal(TimeSpan.FromMinutes(1), Watches.Backoff(TimeSpan.FromSeconds(5), 0));
        var created = new DateTimeOffset(2026, 1, 1, 0, 0, 0, TimeSpan.Zero);
        var task = MakeTask() with { CreatedAt = created.ToUnixTimeMilliseconds() };
        var runs = new TaskRuns(created.AddMinutes(15).ToUnixTimeMilliseconds(), 1, null, null);
        var normal = Watches.NextDue(task, runs, 0)!.Value;
        var backedOff = Watches.NextDue(task, runs, 2)!.Value;
        Assert.True(backedOff - normal > TimeSpan.FromMinutes(40), $"{normal} {backedOff}");
    }

    [Fact]
    public void SplitsAndJoinsCommands()
    {
        Assert.Equal(["bash", "D:/a b/x.sh", "it's", "C:\\x\\y"], Watches.SplitCommand("bash \"D:/a b/x.sh\"  \"it's\" C:\\x\\y"));
        Assert.Equal(["a", "say \"hi\"", ""], Watches.SplitCommand("a 'say \"hi\"' \"\""));
        string[] argv = ["bash", "D:/a b/x.sh", "q\"uote", "", "C:\\p\\"];
        Assert.Equal(argv, Watches.SplitCommand(Watches.JoinCommand(argv)));
        Assert.Equal("bash D:/x.sh", Watches.JoinCommand(["bash", "D:/x.sh"]));
    }

    [Fact]
    public void ParsesAndChecksSources()
    {
        var issues = WatchSources.Parse("github-issues:o-w/r.e_po?label=bug&author=someone&state=all&new=only", out var problem)!;
        Assert.Null(problem);
        Assert.Equal(("github-issues", "o-w", "r.e_po", "all", "bug", "someone", true), (issues.Kind, issues.Owner, issues.Repo, issues.State, issues.Label, issues.Author, issues.NewOnly));
        Assert.Equal(["gh", "issue", "list", "-R", "o-w/r.e_po", "--state", "all", "--label", "bug", "--author", "someone", "--limit", "100", "--json", "number,title,author,updatedAt,url"],
            WatchSources.Argv(issues));
        var prs = WatchSources.Parse("github-prs:o/r", out _)!;
        Assert.Equal(["gh", "pr", "list", "-R", "o/r", "--state", "open", "--limit", "100", "--json", "number,title,author,updatedAt,url"], WatchSources.Argv(prs));
        var file = WatchSources.Parse("github-file:o/r/docs/a.md@release/1.0", out _)!;
        Assert.Equal(("docs/a.md", "release/1.0"), (file.Path, file.Ref));
        Assert.Equal(["gh", "api", "repos/o/r/contents/docs/a.md?ref=release/1.0", "--jq", ".sha"], WatchSources.Argv(file));
        Assert.Equal(["gh", "api", "repos/o/r/contents/a.md", "--jq", ".sha"], WatchSources.Argv(WatchSources.Parse("github-file:o/r/a.md", out _)!));
        foreach (var bad in new[]
        {
            "github-issues:owner", "github-issues:owner/repo?state=draft", "github-issues:owner/repo?x=1", "github-issues:own er/repo",
            "github-issues:owner/repo?label=\"x\"", "github-issues:../repo", "github-issues:o/r?label=--x", "github-file:owner/repo",
            "github-file:owner/repo/a.md@--x", "github-file:o/r/../x", "gitlab:owner/repo", "owner/repo",
        })
        {
            Assert.Null(WatchSources.Parse(bad, out var why));
            Assert.NotNull(why);
        }
    }

    [Fact]
    public void FormatsGhOutput()
    {
        var issues = WatchSources.Parse("github-issues:o/r", out _)!;
        const string json = """
            [{"number":12,"title":"Crash\non start\t ","author":{"login":"ann"},"updatedAt":"2026-12-01T10:00:00Z","url":"https://github.com/o/r/issues/12"},
             {"number":13,"title":"Ghost","author":null,"updatedAt":"2026-12-02T10:00:00Z","url":"https://github.com/o/r/issues/13"},
             {"number":14,"title":"%LONG%","author":{"login":"bo"},"updatedAt":"2026-12-02T11:00:00Z","url":"u"}]
            """;
        var lines = WatchSources.Format(issues, json.Replace("%LONG%", new string('x', 400))).Split('\n');
        Assert.Equal("#12 2026-12-01T10:00:00Z @ann \"Crash on start\" https://github.com/o/r/issues/12", lines[0]);
        Assert.Equal("#13 2026-12-02T10:00:00Z @ghost \"Ghost\" https://github.com/o/r/issues/13", lines[1]);
        Assert.Equal(WatchSources.MaxLine, lines[2].Length);
        Assert.Equal(["#12", "#13", "#14"], Watches.ParseItems(string.Join('\n', lines)).Select(i => i.Key));
        var prs = WatchSources.Parse("github-prs:o/r", out _)!;
        Assert.Equal("#5 t @me \"Fix\" u", WatchSources.Format(prs, """[{"number":5,"title":"Fix","author":{"login":"me"},"updatedAt":"t","url":"u"}]"""));
        Assert.Equal("", WatchSources.Format(prs, "[]"));
        var file = WatchSources.Parse("github-file:o/r/docs/a.md", out _)!;
        Assert.Equal("docs/a.md 3f2a9c", WatchSources.Format(file, "3f2a9c\n"));
        Assert.Throws<System.Text.Json.JsonException>(() => WatchSources.Format(file, "Not Found"));
        Assert.ThrowsAny<System.Text.Json.JsonException>(() => WatchSources.Format(issues, "{\"message\":\"x\"}"));
        Assert.Equal("gh: not logged in", WatchSources.GhProblem(4, "To get started with GitHub CLI, please run:  gh auth login"));
        Assert.Equal("gh: not found on PATH", WatchSources.GhProblem(null, ""));
        Assert.Equal("gh: exit 1: HTTP 404", WatchSources.GhProblem(1, "\nHTTP 404\nmore"));
    }
}
