using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ScheduledTasksTests
{
    static readonly TimeZoneInfo Utc = TimeZoneInfo.Utc;

    static DateTimeOffset At(int y, int mo, int d, int h = 0, int mi = 0, int s = 0) => new(y, mo, d, h, mi, s, TimeSpan.Zero);

    static DateTimeOffset? Next(string rule, DateTimeOffset made, DateTimeOffset after) => Recurrence.Parse(rule, Utc)!.Next(made, after);

    [Fact]
    public void ReadsAndWritesCodexFiles()
    {
        const string text = "version = 1\nid = \"watch-longshot\"\nkind = \"heartbeat\"\nname = \"Watch \\\"it\\\"\"\nprompt = \"a\\nb \\u00e9\"\nstatus = \"ACTIVE\"\nrrule = \"FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=15;BYSECOND=0\"\ntarget_thread_id = \"01a\"\ncreated_at = 1794783674280\nupdated_at = 1794783674280\nextra = true\n";
        var fields = ScheduledTasks.ParseToml(text)!;
        var task = ScheduledTasks.FromFields(fields)!;
        Assert.Equal(("watch-longshot", "Watch \"it\"", "a\nb é", "01a", 1794783674280L), (task.Id, task.Name, task.Prompt, task.TargetThreadId, task.CreatedAt));
        Assert.True(task.Active);
        Assert.Equal("important", task.NotificationPolicy);
        Assert.Equal(fields, ScheduledTasks.ParseToml(ScheduledTasks.WriteToml(fields)));
        Assert.StartsWith("version = 1\nid = \"watch-longshot\"\n", ScheduledTasks.WriteToml(fields));
        Assert.Null(ScheduledTasks.ParseToml("[table]"));
    }

    [Fact]
    public void SavesLoadsAndKeepsRuns()
    {
        var dir = Path.Combine(Path.GetTempPath(), $"reframe-tasks-{Guid.NewGuid():N}");
        try
        {
            ScheduledTasks.Save(dir, new Dictionary<string, object>
            {
                ["version"] = 1L, ["id"] = "daily", ["name"] = "Daily", ["prompt"] = "p", ["rrule"] = "FREQ=DAILY", ["target_thread_id"] = "s", ["created_at"] = 5L,
            });
            var task = Assert.Single(ScheduledTasks.Load(dir));
            ScheduledTasks.Update(dir, task, new Dictionary<string, object> { ["status"] = "PAUSED" }, 9);
            Assert.False(Assert.Single(ScheduledTasks.Load(dir)).Active);
            ScheduledTasks.WriteRuns(dir, "daily", new TaskRuns(7, 2, "delivered", 8));
            Assert.Equal(new TaskRuns(7, 2, "delivered", 8), ScheduledTasks.ReadRuns(dir, "daily"));
            // A run taken but not finished yet is written with nulls (it crashed the shell's timer when read back).
            ScheduledTasks.WriteRuns(dir, "daily", new TaskRuns(7, 1, null, null));
            Assert.Equal(new TaskRuns(7, 1, null, null), ScheduledTasks.ReadRuns(dir, "daily"));
            File.WriteAllText(Path.Combine(dir, "daily", "runs.json"), """{"lastRunAt":"x","runs":[],"lastResultAt":true}""");
            Assert.Equal(new TaskRuns(null, 0, null, null), ScheduledTasks.ReadRuns(dir, "daily"));
            // It was paused since the task was read: neither changed nor deleted.
            Assert.Throws<IOException>(() => ScheduledTasks.Delete(dir, task));
            Assert.Throws<IOException>(() => ScheduledTasks.Update(dir, task, new Dictionary<string, object> { ["name"] = "Mine" }, 10));
            var paused = Assert.Single(ScheduledTasks.Load(dir));
            Assert.Equal("Daily", paused.Name);
            ScheduledTasks.Delete(dir, paused);
            Assert.Empty(ScheduledTasks.Load(dir));
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void KeepsANewChatTasksModelAndEffort()
    {
        const string text = "version = 1\nid = \"routine\"\nkind = \"new_chat\"\nname = \"Routine\"\nprompt = \"p\"\nrrule = \"FREQ=DAILY\"\ntarget_thread_id = \"s1\"\neffort = \"low\"\nmodel = \"sonnet\"\n";
        var parsed = ScheduledTasks.ParseToml(text)!;
        var routine = ScheduledTasks.FromFields(parsed)!;
        Assert.Equal(("sonnet", "low"), (routine.Model, routine.Effort));
        Assert.Equal(parsed, ScheduledTasks.ParseToml(ScheduledTasks.WriteToml(parsed)));
        // A task that runs in its thread has none; an unknown effort or a model with spaces is not taken.
        var inThread = ScheduledTasks.FromFields(new Dictionary<string, object>(parsed) { ["kind"] = "heartbeat" })!;
        Assert.Equal<(string?, string?)>((null, null), (inThread.Model, inThread.Effort));
        var odd = ScheduledTasks.FromFields(new Dictionary<string, object>(parsed) { ["model"] = "a b", ["effort"] = "huge" })!;
        Assert.Equal<(string?, string?)>((null, null), (odd.Model, odd.Effort));

        var dir = Path.Combine(Path.GetTempPath(), $"reframe-tasks-{Guid.NewGuid():N}");
        try
        {
            ScheduledTasks.Save(dir, parsed);
            var saved = Assert.Single(ScheduledTasks.Load(dir));
            // Pausing and moving keep them; an empty value removes one.
            ScheduledTasks.Update(dir, saved, new Dictionary<string, object> { ["status"] = "PAUSED", ["target_thread_id"] = "s2" }, 9);
            var paused = Assert.Single(ScheduledTasks.Load(dir));
            Assert.Equal(("sonnet", "low", "s2", false), (paused.Model, paused.Effort, paused.TargetThreadId, paused.Active));
            ScheduledTasks.Update(dir, paused, new Dictionary<string, object> { ["model"] = "", ["effort"] = "max" }, 10);
            var changed = Assert.Single(ScheduledTasks.Load(dir));
            Assert.Equal<(string?, string?)>((null, "max"), (changed.Model, changed.Effort));
            Assert.False(changed.Fields.ContainsKey("model"));
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void HeadsAChildRunWithItsParent()
    {
        var header = ScheduledTasks.ChildRunHeader("Nightly sync", "Lead");
        Assert.StartsWith("[Reframe scheduled task \"Nightly sync\" of the thread \"Lead\": this is a new thread for one run.", header);
        Assert.Contains("message_thread (name \"Lead\")", header);
        Assert.EndsWith("]", header);
        Assert.DoesNotContain("\n", header);
    }

    [Fact]
    public void KnowsTheThreadsOfNewChatRuns()
    {
        var task = new ScheduledTask("sync", "new_chat", "Upstream watch", "p", "ACTIVE", "FREQ=DAILY", "parent", "important", 0, 0, new Dictionary<string, object>());
        var name = ScheduledTasks.RunThreadName(task, new DateTimeOffset(2026, 12, 6, 10, 1, 0, TimeSpan.Zero));
        Assert.Equal("Upstream watch 12-06 10:01", name);
        var made = NewSession.CreateRecord(new NewSessionRequest("C:\\x", "chatgpt", name, OpenedBy: "parent", RunOf: "sync"), new Preferences(), "r", "c", 5);
        var state = new AppState();
        state.Sessions["r"] = made;
        // Kept over a restart.
        var run = StateParser.Parse(StateJson.ToText(state)).State!.Sessions["r"];
        Assert.Equal(("sync", 5d), (run.RunOf, run.RunAt));
        // Its task does not matter any more (renamed, changed or deleted during the run, the thread is still the run's), nor its name.
        Assert.True(ScheduledTasks.IsRunThread(run, []));
        run.Name = "Upstream watch 12-06 10.01";
        Assert.True(ScheduledTasks.IsRunThread(run, []));
        // Its name alone does not make it one (it would be deleted): another thread named alike, or one the user wrote in.
        Assert.False(ScheduledTasks.IsRunThread(new SessionRecord { Name = name, OpenedBy = "parent" }, [task]));
        Assert.False(ScheduledTasks.IsRunThread(new SessionRecord { Name = name, RunOf = "sync", RunAt = 5 }, [task]));
        // Renamed, even to a name like a run's: whoever named it keeps it.
        state.Sessions["r"] = run;
        Assert.True(ShellActions.Rename(state, "r", "Mine 12-06 10:01"));
        Assert.False(ScheduledTasks.IsRunThread(run, [task]));
    }

    [Theory]
    [InlineData("Upstream watch 12-06 10:01", true)]
    [InlineData("Upstream watch 02-29 10.01", true)]     // another culture's separator, a leap day
    [InlineData("Upstream watch keep", false)]           // renamed before a rename cleared RunOf
    [InlineData("Keep 12-06 10:01", false)]              // also when the date was kept
    [InlineData("Upstream watch 12-06 10:01 keep", false)]
    [InlineData("Upstream watch 13-06 10:01", false)]
    [InlineData("Upstream watch 12-06 1001", false)]
    [InlineData("Upstream watch12-06 10:01", false)]
    [InlineData("Upstream watch", false)]
    [InlineData(null, false)]
    public void ARunsThreadFromBeforeItsRunWasRecordedNeedsTheNameItsTaskGivesIt(string? name, bool isRuns)
    {
        var task = new ScheduledTask("sync", "new_chat", "Upstream watch", "p", "ACTIVE", "FREQ=DAILY", "parent", "important", 0, 0, new Dictionary<string, object>());
        var run = new SessionRecord { Id = "r", Name = name, OpenedBy = "parent", RunOf = "sync" };
        Assert.Equal(isRuns, ScheduledTasks.IsRunThread(run, [task]));
        // Its task is gone or has another name now: in doubt it stays.
        Assert.False(ScheduledTasks.IsRunThread(run, []));
        Assert.False(ScheduledTasks.IsRunThread(run, [task with { Name = "Upstream" }]));
    }

    [Fact]
    public void ARunsThreadIsDeletedUnlessTheUserWroteInIt()
    {
        string? Stays(string id) => ScheduledTasks.RunThreadStays(InputGuard.UserWrote(id), false, false, false);
        // What the terminal answers at every start of the client, and focus: nobody wrote.
        InputGuard.NoteUser("run1", "\u001b[?61;4;6;7;14;21;22;23;24;28;32;42;52c");
        InputGuard.NoteUser("run1", "\u001b[?0u");
        InputGuard.NoteUser("run1", "\u001b[I\u001b[O");
        Assert.Null(Stays("run1"));
        InputGuard.NoteUser("run1", "wait");
        Assert.Equal("the user wrote in its terminal", Stays("run1"));
        InputGuard.Forget("run1");
        Assert.Null(Stays("run1"));
        Assert.NotNull(ScheduledTasks.RunThreadStays(false, startFailed: true, false, false));
        Assert.NotNull(ScheduledTasks.RunThreadStays(false, false, draft: true, false));
        Assert.NotNull(ScheduledTasks.RunThreadStays(false, false, false, shown: true));
    }

    [Fact]
    public void FollowsTheRules()
    {
        var made = At(2026, 11, 16, 10, 27, 7); // a Monday
        Assert.Equal(At(2026, 11, 23, 9, 15), Next("FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=15;BYSECOND=0", made, made));
        Assert.Equal(At(2026, 11, 16, 17, 30), Next("FREQ=WEEKLY;BYDAY=MO,TH;BYHOUR=17;BYMINUTE=30;BYSECOND=0", made, made));
        Assert.Equal(At(2026, 11, 17, 9, 0), Next("FREQ=DAILY;BYHOUR=9;BYMINUTE=0;BYSECOND=0", made, made));
        Assert.Equal(At(2026, 11, 16, 16, 30, 7), Next("FREQ=DAILY;BYHOUR=16;BYMINUTE=30", made, made));
        Assert.Equal(At(2026, 11, 16, 16, 27, 7), Next("FREQ=HOURLY;INTERVAL=6", made, made));
        Assert.Equal(At(2026, 11, 16, 10, 32, 7), Next("FREQ=MINUTELY;INTERVAL=5", made, made));
        Assert.Equal(At(2026, 11, 19, 9, 0), Next("FREQ=DAILY;INTERVAL=3;BYHOUR=9;BYMINUTE=0;BYSECOND=0", made, made));
        Assert.Equal(At(2026, 12, 1, 8, 0), Next("FREQ=MONTHLY;BYMONTHDAY=1;BYHOUR=8;BYMINUTE=0;BYSECOND=0", made, made));
        // COUNT: the eighth run is the last.
        const string eight = "FREQ=DAILY;BYHOUR=10;BYMINUTE=0;BYSECOND=0;COUNT=8";
        Assert.Equal(At(2026, 11, 24, 10, 0), Next(eight, made, At(2026, 11, 23, 12)));
        Assert.Null(Next(eight, made, At(2026, 11, 24, 12)));
        Assert.Null(Next("FREQ=DAILY;BYHOUR=9;UNTIL=20261118", made, At(2026, 11, 18, 10)));
        // DTSTART with a zone: 17:00 in Bucharest is 15:00 UTC in March.
        var bucharest = Recurrence.Parse("DTSTART;TZID=Europe/Bucharest:20270301T170000\nRRULE:FREQ=WEEKLY;BYDAY=MO;BYHOUR=17;BYMINUTE=0;BYSECOND=0")!;
        Assert.Equal(At(2027, 3, 1, 15, 0), bucharest.Next(made, made)!.Value.ToUniversalTime());
        foreach (var bad in new[] { "BYHOUR=9", "FREQ=YEARLY", "FREQ=MINUTELY", "FREQ=DAILY;BYSETPOS=1", "FREQ=WEEKLY;BYDAY=1MO" })
            Assert.Null(Recurrence.Parse(bad, Utc));
    }

    [Fact]
    public void AMissedRunIsDueOnceAndTheScheduleGoesOn()
    {
        var created = new DateTimeOffset(2026, 11, 1, 8, 0, 0, TimeZoneInfo.Local.GetUtcOffset(new DateTime(2026, 11, 1, 8, 0, 0)));
        var task = new ScheduledTask("t", "heartbeat", "T", "p", "ACTIVE", "FREQ=DAILY;BYHOUR=9;BYMINUTE=0;BYSECOND=0", "s", "important",
            created.ToUnixTimeMilliseconds(), 0, new Dictionary<string, object>());
        var jitter = ScheduledTasks.JitterSeconds("t");
        var first = ScheduledTasks.NextDue(task, new TaskRuns(null, 0, null, null))!.Value;
        Assert.Equal(new DateTime(2026, 11, 1, 9, 0, jitter), first.LocalDateTime);
        // Last run days ago: due once (the first missed time), then from the run on.
        var ranAt = new DateTimeOffset(new DateTime(2026, 11, 10, 12, 0, 0), TimeZoneInfo.Local.GetUtcOffset(new DateTime(2026, 11, 10, 12, 0, 0)));
        Assert.Equal(new DateTime(2026, 11, 11, 9, 0, jitter), ScheduledTasks.NextDue(task, new TaskRuns(ranAt.ToUnixTimeMilliseconds(), 3, null, null))!.Value.LocalDateTime);
        Assert.Equal("[Reframe scheduled task: T (t)]\np", ScheduledTasks.RunText(task));
    }

    [Fact]
    public void DescribesCommonRules()
    {
        Assert.Equal("Mon at 09:15", ScheduledTasks.Describe("FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=15;BYSECOND=0"));
        Assert.Equal("Daily at 10:00 (8 times)", ScheduledTasks.Describe("FREQ=DAILY;BYHOUR=10;BYMINUTE=0;BYSECOND=0;COUNT=8"));
        Assert.Equal("Every 6 hours", ScheduledTasks.Describe("FREQ=HOURLY;INTERVAL=6"));
        Assert.Equal("nonsense", ScheduledTasks.Describe("nonsense"));
    }

    [Fact]
    public void FindsCodexTasksForThreadsOfTheSameName()
    {
        var names = ScheduledTasks.CodexThreadNames([
            """{"id":"c1","thread_name":"Old name","updated_at":"x"}""",
            """{"id":"c1","thread_name":"Longshot mirror","updated_at":"y"}""",
            """{"id":"c2","thread_name":"Elsewhere"}""",
            "not json",
        ]);
        ScheduledTask Codex(string id, string thread) => new(id, "heartbeat", id, "p", "ACTIVE", "FREQ=DAILY", thread, "important", 1, 1,
            new Dictionary<string, object> { ["id"] = id, ["target_thread_id"] = thread, ["prompt"] = "p", ["rrule"] = "FREQ=DAILY" });
        var codex = new[] { Codex("watch", "c1"), Codex("other", "c2"), Codex("done", "c1") };
        var own = new[] { Codex("done", "r1") with { Fields = new Dictionary<string, object> { ["imported_from"] = "codex:done" } } };
        var found = ScheduledTasks.CodexCandidates(codex, names, [("r1", "longshot mirror "), ("r2", "Other")], own);
        var only = Assert.Single(found);
        Assert.Equal(("watch", "Longshot mirror", "r1"), (only.Task.Id, only.ThreadName, only.SessionId));
        // 42 in base 36 is 16; that id is taken.
        var fields = ScheduledTasks.Imported(only, new HashSet<string> { "watch-16" }, 40, 42);
        Assert.Equal(("watch-16-2", "r1", "codex:watch", 40L), ((string)fields["id"], (string)fields["target_thread_id"], (string)fields["imported_from"], (long)fields["updated_at"]));
    }

    [Fact]
    public void TheWakeUpTaskStartsReframeInTheTrayOnce()
    {
        var xml = ScheduledTasks.WakeTaskXml(@"D:\Tools\Reframe\releases\x\reframe.exe", new DateTime(2026, 11, 17, 9, 0, 30), @"PC\me");
        Assert.Contains("<StartBoundary>2026-11-17T09:00:30</StartBoundary>", xml);
        Assert.Contains("<Arguments>--autostart</Arguments>", xml);
        Assert.Contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>", xml);
        Assert.Contains("<UserId>PC\\me</UserId>", xml);
        System.Xml.Linq.XDocument.Parse(xml[xml.IndexOf("<Task", StringComparison.Ordinal)..]);
        Assert.StartsWith("Reframe wake-up ", ScheduledTasks.WakeTaskName(@"D:\Tools\Reframe\profiles\ClaudeGPT"));
    }

    [Fact]
    public void Makes_a_task_for_a_thread_as_the_host_does()
    {
        var dir = Path.Combine(Path.GetTempPath(), $"reframe-tasks-{Guid.NewGuid():N}");
        try
        {
            // The same moments give the same ids as in the host's tests.
            const long At = 1_798_653_600_000;
            var last = dir + ".lock";
            File.WriteAllText(last, "no time");
            string Made(string name, long now, string rrule = "FREQ=DAILY;BYHOUR=9;BYMINUTE=0")
            {
                var chosen = new Dictionary<string, object> { ["name"] = name, ["prompt"] = "Write the report.", ["rrule"] = rrule, ["notification_policy"] = "all" };
                var id = (string)ScheduledTasks.Create(dir, "thread-1", chosen, now)["id"];
                Assert.True(ScheduledTasks.ValidId(id), id);
                return id;
            }
            // Deleted and made anew with the same name, it is another task: in the same millisecond, and after the clock was set back (at last by an
            // hour). It was made when the clock says so.
            foreach (var (now, number, id) in new[]
            {
                (At, At, "report-myafww00"), (At, At + 1, "report-myafww01"), (At - 5000, At + 2, "report-myafww02"),
                (At + 3_600_000, At + 3_600_000, "report-myai21s0"), (At, At + 3_600_001, "report-myai21s1"),
            })
            {
                Assert.Equal(id, Made("Report!", now));
                var task = ScheduledTasks.Read(dir, id)!;
                Assert.Equal((id, "thread-1", "all", true, now, now), (task.Id, task.TargetThreadId, task.NotificationPolicy, task.Active, task.CreatedAt, task.UpdatedAt));
                Assert.Equal($"{number}", File.ReadAllText(last));
                ScheduledTasks.Delete(dir, task);
            }
            // At is 18:00 and the last number 19:00: what is due once at 18:30 is due then, also when it comes from Codex.
            var once = ScheduledTasks.Read(dir, Made("Once", At, "DTSTART;TZID=UTC:20261230T183000\nRRULE:FREQ=DAILY;COUNT=1"))!;
            var imported = ScheduledTasks.Read(dir, ScheduledTasks.Import(dir, new ScheduledTasks.CodexCandidate(once with { Id = "codex" }, "x", "s3"), At))!;
            Assert.Equal(At, imported.UpdatedAt);
            Assert.Equal(At, ScheduledTasks.ReadRuns(dir, imported.Id).LastRunAt);
            foreach (var task in new[] { once, imported })
                Assert.Equal(DateTimeOffset.FromUnixTimeMilliseconds(At).AddMinutes(30).AddSeconds(ScheduledTasks.JitterSeconds(task.Id)), ScheduledTasks.NextDue(task, ScheduledTasks.ReadRuns(dir, task.Id)));
            // A host made one since.
            File.WriteAllText(last, $"{At + 34}");
            Assert.Equal("task-myafww0z", Made("★★", At));
            // A long name is cut at 60 characters.
            Assert.EndsWith("-repo-myafww10", Made(string.Concat(Enumerable.Repeat("Report ", 20)), At));
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, true);
            File.Delete(dir + ".lock");
        }
    }

    [Fact]
    public void Changes_the_folder_only_while_nobody_else_does()
    {
        var root = Path.Combine(Path.GetTempPath(), $"reframe-tasks-{Guid.NewGuid():N}");
        var dir = Path.Combine(root, "tasks");
        try
        {
            Dictionary<string, object> Chosen(string prompt) => new() { ["name"] = "Report", ["prompt"] = prompt, ["rrule"] = "FREQ=DAILY" };
            var theirs = ScheduledTasks.NewTask(dir, "s2", Chosen("Theirs."), 1, 1);
            var codex = new ScheduledTasks.CodexCandidate(ScheduledTasks.FromFields(theirs)! with { Id = "report" }, "x", "s3");
            // A host is between its choice of an id and its save, in the same millisecond: the shell waits, and takes the next one.
            var held = TasksLock.Hold(dir);
            var made = Task.Run(() => (string)ScheduledTasks.Create(dir, "s1", Chosen("Mine."), 1)["id"]);
            Directory.CreateDirectory(Path.Combine(dir, "report-1"));
            File.WriteAllText(Path.Combine(dir, "report-1", ScheduledTasks.FileName), ScheduledTasks.WriteToml(theirs));
            held.Dispose();
            Assert.Equal("report-1-2", made.GetAwaiter().GetResult());
            Assert.Equal("report-2", ScheduledTasks.Import(dir, codex, 1));
            var task = ScheduledTasks.Read(dir, "report-1")!;
            Assert.Equal("Theirs.", task.Prompt);
            // While it stays taken nothing is written or deleted.
            using (TasksLock.Hold(dir))
                foreach (var change in new Action[]
                {
                    () => ScheduledTasks.Create(dir, "s1", Chosen("More."), 4),
                    () => ScheduledTasks.Import(dir, codex, 4),
                    () => ScheduledTasks.Update(dir, task, new Dictionary<string, object> { ["status"] = "PAUSED" }, 4),
                    () => ScheduledTasks.Delete(dir, task),
                })
                    Assert.ThrowsAny<IOException>(change);
            Assert.Equal(["report-1", "report-1-2", "report-2"], ScheduledTasks.Load(dir).Select(t => t.Id).Order());
            Assert.True(ScheduledTasks.Read(dir, "report-1")!.Active);
        }
        finally
        {
            if (Directory.Exists(root)) Directory.Delete(root, true);
        }
    }
}
