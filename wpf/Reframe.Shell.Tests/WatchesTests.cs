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
            }, 1000, 1000);
            Assert.False(fields.ContainsKey("watch_source"));
            ScheduledTasks.Save(dir, fields);
            var task = ScheduledTasks.Load(dir).Single();
            Assert.Equal(["bash", "w.sh"], task.Watch!);
            ScheduledTasks.Update(dir, task, new Dictionary<string, object> { ["watch"] = new List<string>() }, 2000);
            Assert.False(ScheduledTasks.Load(dir).Single().IsWatch);
            Watches.WriteState(dir, task.Id, new WatchState("x", new() { ["#1"] = "#1 a" }, 2, "y"));
            Assert.Equal(("x", "#1 a", 2, "y"), Watches.ReadState(dir, task.Id) is { } s ? (s.Command, s.Items["#1"], s.Failures, s.Failing) : default);
            Assert.Null(Watches.ReadState(dir, task.Id)!.Pending);
            // A wake kept at a stop: its items come back with the state.
            Watches.WriteState(dir, task.Id, new WatchState("x", new() { ["#1"] = "#1 a" }, 0, Pending: ["#2 b", "#3 c"]));
            Assert.Equal(["#2 b", "#3 c"], Watches.ReadState(dir, task.Id)!.Pending!);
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

    [Fact]
    public void ParsesUpstreamSources()
    {
        var releases = WatchSources.Parse(@"github-releases:MorpheApp/morphe-manager?stable=only&match=^v2\.&after=v2.9.0", out var problem)!;
        Assert.Null(problem);
        Assert.Equal((true, @"^v2\.", "v2.9.0", true), (releases.StableOnly, releases.Match, releases.After, releases.BaselineNone));
        Assert.Equal(["gh", "release", "list", "-R", "MorpheApp/morphe-manager", "-L", "30", "--json", "tagName,name,publishedAt,isPrerelease,isDraft,isLatest"],
            WatchSources.Argv(releases));
        Assert.False(WatchSources.Parse("github-releases:o/r", out _)!.BaselineNone);
        Assert.True(WatchSources.Parse("github-issues:o/r?baseline=none", out _)!.BaselineNone);
        Assert.True(WatchSources.Parse("github-file:o/r/a.md@main?baseline=none", out _)!.BaselineNone);
        var commits = WatchSources.Parse("github-commits:o/r@release/1.x?baseline=none", out _)!;
        Assert.Equal(("release/1.x", true), (commits.Ref, commits.BaselineNone));
        Assert.Equal(["gh", "api", "repos/o/r/commits/release/1.x", "--jq", "{sha: .sha, message: .commit.message}"], WatchSources.Argv(commits));
        Assert.Equal(["gh", "api", "repos/o/r/commits/HEAD", "--jq", "{sha: .sha, message: .commit.message}"], WatchSources.Argv(WatchSources.Parse("github-commits:o/r", out _)!));
        var tags = WatchSources.Parse("github-tags:o/r?stable=only&match=^v", out _)!;
        Assert.Equal(["gh", "api", "repos/o/r/tags?per_page=30"], WatchSources.Argv(tags));
        foreach (var bad in new[]
        {
            "github-releases:o/r?new=only", "github-releases:o/r?stable=yes", "github-releases:o/r?after=v1/2", "github-releases:o/r?match=",
            "github-releases:o/r?match=(", "github-releases:o/r?match=" + new string('a', 201), "github-releases:o/r/x", "github-issues:o/r?baseline=all",
            "github-issues:o/r?stable=only", "github-commits:o/r@", "github-commits:o/r@-x", "github-commits:o/r@a..b", "github-commits:o/r@a~1",
            "github-commits:o/r?match=x", "github-tags:o/r?after=v1", "github-tags:o/r?match=a\u0007b",
        })
        {
            Assert.Null(WatchSources.Parse(bad, out var why));
            Assert.NotNull(why);
        }
        WatchSources.Parse("github-releases:o/r?x=1", out var unknown);
        Assert.Contains("github-releases:OWNER/REPO", unknown);
    }

    const string ReleasesJson = """
        [{"isDraft":false,"isLatest":true,"isPrerelease":false,"name":"v2.10.1","publishedAt":"2026-12-02T20:58:48Z","tagName":"v2.10.1"},
         {"isDraft":true,"isLatest":false,"isPrerelease":false,"name":"Next","publishedAt":null,"tagName":"v2.11.0"},
         {"isDraft":false,"isLatest":false,"isPrerelease":false,"name":"v2.10.0","publishedAt":"2026-12-02T16:44:53Z","tagName":"v2.10.0"},
         {"isDraft":false,"isLatest":false,"isPrerelease":true,"name":"v2.9.1-dev.3","publishedAt":"2026-12-01T19:34:49Z","tagName":"v2.9.1-dev.3"},
         {"isDraft":false,"isLatest":false,"isPrerelease":false,"name":"Beta\nbuild","publishedAt":"2026-11-30T10:00:00Z","tagName":"v2.9.1-Beta1"},
         {"isDraft":false,"isLatest":false,"isPrerelease":false,"name":"v2.9.0","publishedAt":"2026-11-20T10:00:00Z","tagName":"v2.9.0"},
         {"isDraft":false,"isLatest":false,"isPrerelease":false,"name":"old","publishedAt":"2026-10-01T10:00:00Z","tagName":"v1.0.0"}]
        """;

    static string[] Releases(string source) => WatchSources.Format(WatchSources.Parse(source, out _)!, ReleasesJson).Split('\n');

    [Fact]
    public void FormatsReleases()
    {
        var all = Releases("github-releases:o/r");
        Assert.Equal(6, all.Length);
        Assert.Equal("v2.10.1 2026-12-02T20:58:48Z \"v2.10.1\"", all[0]);
        Assert.Equal("v2.9.1-dev.3 2026-12-01T19:34:49Z \"v2.9.1-dev.3\" prerelease", all[2]);
        Assert.Equal("v2.9.1-Beta1 2026-11-30T10:00:00Z \"Beta build\"", all[3]);
        Assert.DoesNotContain(all, l => l.StartsWith("v2.11.0"));
        // stable=only: prereleases and prerelease-looking tags (any case) go.
        Assert.Equal(["v2.10.1", "v2.10.0", "v2.9.0", "v1.0.0"], Releases("github-releases:o/r?stable=only").Select(Watches.KeyOf));
        // after: only those published after the tag; an unknown tag keeps them all.
        Assert.Equal(["v2.10.1", "v2.10.0"], Releases("github-releases:o/r?stable=only&after=v2.9.0").Select(Watches.KeyOf));
        Assert.Equal(["v2.10.1", "v2.10.0", "v2.9.1-dev.3", "v2.9.1-Beta1"], Releases("github-releases:o/r?after=v2.9.0").Select(Watches.KeyOf));
        Assert.Equal(4, Releases("github-releases:o/r?stable=only&after=v9.9.9").Length);
        Assert.Equal(["v2.10.1", "v2.10.0"], Releases(@"github-releases:o/r?match=^v2\.10\.").Select(Watches.KeyOf));
        Assert.Equal("", WatchSources.Format(WatchSources.Parse("github-releases:o/r", out _)!, "[]"));
        Assert.ThrowsAny<System.Text.Json.JsonException>(() => WatchSources.Format(WatchSources.Parse("github-releases:o/r", out _)!, "{}"));
    }

    [Fact]
    public void FormatsCommitsAndTags()
    {
        var commits = WatchSources.Parse("github-commits:o/r@main", out _)!;
        var subject = new string('s', 150);
        var line = WatchSources.Format(commits, $$"""{"message":"{{subject}}\n\nbody","sha":"30340b8d47a2"}""");
        Assert.StartsWith("main 30340b8d47a2 sss", line);
        Assert.Equal("main 30340b8d47a2 ".Length + WatchSources.MaxSubject, line.Length);
        Assert.Equal("HEAD abc1 Fix it", WatchSources.Format(WatchSources.Parse("github-commits:o/r", out _)!, """{"message":"Fix it","sha":"abc1"}"""));
        Assert.ThrowsAny<System.Text.Json.JsonException>(() => WatchSources.Format(commits, """{"message":"x"}"""));
        Assert.ThrowsAny<System.Text.Json.JsonException>(() => WatchSources.Format(commits, "[]"));
        const string tagsJson = """
            [{"name":"v2.10.1","commit":{"sha":"03be72f3","url":"u"}},{"name":"v2.10.1-rc.1","commit":{"sha":"aa11"}},{"name":"nightly","commit":{"sha":"bb22"}}]
            """;
        Assert.Equal("v2.10.1 03be72f3\nv2.10.1-rc.1 aa11\nnightly bb22", WatchSources.Format(WatchSources.Parse("github-tags:o/r", out _)!, tagsJson));
        Assert.Equal("v2.10.1 03be72f3\nnightly bb22", WatchSources.Format(WatchSources.Parse("github-tags:o/r?stable=only", out _)!, tagsJson));
        Assert.Equal("v2.10.1 03be72f3", WatchSources.Format(WatchSources.Parse("github-tags:o/r?stable=only&match=^v", out _)!, tagsJson));
    }

    [Fact]
    public void BaselineNoneReportsTheFirstRun()
    {
        var first = Watches.ParseItems("v2.10.1 a\nv2.10.0 b");
        Assert.Empty(Watches.NewItems(null, first));
        Assert.Equal(["v2.10.1 a", "v2.10.0 b"], Watches.NewItems(null, first, baselineNone: true));
        // After the first run it diffs as usual.
        Assert.Empty(Watches.NewItems(Items("v2.10.1 a\nv2.10.0 b"), first, baselineNone: true));
        var fields = new Dictionary<string, object> { ["watch"] = new List<string> { "bash", "w.sh" }, ["watch_baseline"] = "none" };
        Assert.True(MakeTask("", fields).WatchBaselineNone);
        Assert.False(MakeTask().WatchBaselineNone);
    }

    [Fact]
    public void BacksOffOnlyTheCommandThatFailed()
    {
        ScheduledTask Watching(params string[] argv) => ScheduledTasks.FromFields(new Dictionary<string, object>
        {
            ["id"] = "w", ["kind"] = "heartbeat", ["name"] = "W", ["prompt"] = "", ["status"] = "ACTIVE", ["rrule"] = "FREQ=HOURLY",
            ["target_thread_id"] = "s", ["watch"] = argv.ToList(),
        })!;
        var failing = Watching("bash", "missing.sh");
        var state = new WatchState("", [], 6, Watches.CommandKey(failing));
        Assert.Equal(6, Watches.FailuresOf(state, failing));
        // The thread changed the command: it runs on schedule again.
        Assert.Equal(0, Watches.FailuresOf(state, Watching("C:/Program Files/Git/bin/bash.exe", "missing.sh")));
        // A state from before failures were tied to their command.
        Assert.Equal(0, Watches.FailuresOf(new WatchState("", [], 6), failing));
        Assert.Equal(0, Watches.FailuresOf(null, failing));
    }

    [Fact]
    public void ABareBashIsGitBash()
    {
        var git = @"C:\Program Files\Git\bin\bash.exe";
        Assert.Equal(git, Watches.ProgramOf("bash", null, @"C:\Program Files", p => p == git));
        Assert.Equal(@"D:\Git\bash.exe", Watches.ProgramOf("sh", @"D:\Git\bash.exe", @"C:\Program Files", _ => true));
        Assert.Equal("bash", Watches.ProgramOf("bash", null, @"C:\Program Files", _ => false));
        Assert.Equal("gh", Watches.ProgramOf("gh", null, @"C:\Program Files", _ => true));
    }
}
