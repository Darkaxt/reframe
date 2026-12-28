using System.Windows;
using Reframe.Shell;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

[Collection("theme")] // Shares the Application with OverviewPaneTests.
public class StageBoardTests
{
    [Fact]
    public void AThreadsRecordGivesItsStageWithEveryCriterion()
    {
        const string body = "## Current state\r\n\r\n**Next:** Wire it\r\n**Done:** Parser\r\n**CI:** success\r\n\r\n## Criteria\r\n"
            + "- [x] T1 `First` one\r\n  1. [ ] T2 **nested**\r\n- [X] T3 third\r\n- [] not one\r\n```\r\n- [ ] in a fence\r\n```\r\n";
        string Record(string extra) => $$"""{"issue":"acme/alpha#42","title":"Planner","url":"https://github.com/Acme/Alpha/issues/42","body":{{System.Text.Json.JsonSerializer.Serialize(body)}},{{extra}}}""";
        var updated = new DateTimeOffset(2026, 12, 20, 12, 0, 0, TimeSpan.Zero);
        var ms = updated.ToUnixTimeMilliseconds();

        var stage = StageBoard.ParseThread(Record($"\"open\":true,\"blocked\":false,\"owner_epoch\":2,\"updated_ms\":{ms}"))!;
        Assert.Equal((42, "Planner", StagePhase.Active, "2 of 3"), (stage.Number, stage.Title, stage.Phase, stage.Count));
        Assert.Equal(["T1 First one", "T2 nested", "T3 third"], stage.Criteria.Select(c => c.Text));
        Assert.Equal(("Wire it", "Parser", "success"), (stage.Next, stage.Done, stage.Ci));
        Assert.Null(stage.Stale(updated.AddDays(2)));
        Assert.Equal("No update for 4 days", stage.Stale(updated.AddDays(4)));

        Assert.Equal(StagePhase.Blocked, StageBoard.ParseThread(Record("\"open\":true,\"blocked\":true,\"owner_epoch\":1"))!.Phase);
        // Finished: shown as done, and never as out of date.
        var done = StageBoard.ParseThread(Record($"\"open\":false,\"closed\":true,\"owner_epoch\":1,\"updated_ms\":{ms}"))!;
        Assert.Equal(StagePhase.Done, done.Phase);
        Assert.Null(done.Stale(updated.AddDays(9)));
        // Neither open nor closed as completed: GitHub never confirmed it, or it can no longer be used.
        Assert.Null(StageBoard.ParseThread(Record($"\"open\":false,\"owner_epoch\":1,\"updated_ms\":{ms}")));
        Assert.Null(StageBoard.ParseThread(Record("\"open\":false,\"closed\":false,\"owner_epoch\":1")));
        // Handed over, without a stage, half written.
        Assert.Null(StageBoard.ParseThread(Record("\"open\":false,\"owner_epoch\":0")));
        Assert.Null(StageBoard.ParseThread("""{"issue":"","owner_epoch":1}"""));
        Assert.Null(StageBoard.ParseThread("{\"issue\":"));
        Assert.Null(StageBoard.ParseThread("""{"issue":"acme/alpha#1","open":true,"owner_epoch":1,"body":"No boxes."}""")!.Count);
    }

    [Fact]
    public void Scans_records_for_owners_epoch_zero_broken_files_and_shared_repos()
    {
        var root = Directory.CreateTempSubdirectory("reframe-stages-").FullName;
        try
        {
            File.WriteAllText(Path.Combine(root, "thread-a.json"), """{"issue":"acme/alpha#12","owner_epoch":2}""");
            File.WriteAllText(Path.Combine(root, "thread-b.json"), """{"issue":"acme/alpha#15","owner_epoch":1}""");
            File.WriteAllText(Path.Combine(root, "thread-old.json"), """{"issue":"acme/alpha#12","owner_epoch":1}""");
            File.WriteAllText(Path.Combine(root, "thread-zero.json"), """{"issue":"acme/beta#7","owner_epoch":0}""");
            File.WriteAllText(Path.Combine(root, "thread-broken.json"), """{"issue":"acme/gamma#3","owner_ep""");
            File.WriteAllText(Path.Combine(root, "thread-bad-repo.json"), """{"issue":"bad repo/name#1","owner_epoch":1}""");
            File.WriteAllText(Path.Combine(root, "notes.txt"), "not a json record");
            var reminded = Directory.CreateDirectory(Path.Combine(root, "reminded")).FullName;
            File.WriteAllText(Path.Combine(reminded, "thread-rem.json"), """{"issue":"acme/delta#9","owner_epoch":1}""");

            var records = StageBoard.ScanRecords(root);

            Assert.Equal(["acme/alpha", "acme/beta"], records.Repositories);
            Assert.Equal("thread-a", records.Owners["acme/alpha#12"]);
            Assert.Equal("thread-b", records.Owners["acme/alpha#15"]);
            Assert.False(records.Owners.ContainsKey("acme/beta#7"));
            Assert.Equal(2, records.Owners.Count);
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }

    [Fact]
    public void Missing_stages_directory_returns_empty()
    {
        var missing = Path.Combine(Path.GetTempPath(), $"reframe-stages-missing-{Guid.NewGuid():N}");
        var records = StageBoard.ScanRecords(missing);
        Assert.Empty(records.Repositories);
        Assert.Empty(records.Owners);
    }

    [Fact]
    public void Parses_graphql_active_blocked_not_started_no_milestone_and_bugs()
    {
        const string json = """
            {
              "data": {
                "repository": {
                  "nameWithOwner": "Acme/Alpha",
                  "stages": { "totalCount": 4 },
                  "active": {
                    "totalCount": 2,
                    "nodes": [
                      {
                        "number": 12,
                        "title": "Stage 1: Core",
                        "url": "https://github.com/Acme/Alpha/issues/12",
                        "body": "## Current state\n\n**Next:** Finish parser\n**Updated:** 2026-12-20 10:30 UTC\n\n## Criteria\n- [ ] R1\n",
                        "updatedAt": "2026-12-22T08:00:00Z",
                        "milestone": { "title": "Milestone One" }
                      },
                      {
                        "number": 13,
                        "title": "Stage 2: Integration",
                        "url": "https://github.com/Acme/Alpha/issues/13",
                        "body": "## Current state\n\n**Waiting for:** Upstream schema\n",
                        "updatedAt": "2026-12-21T09:15:00Z",
                        "labels": { "nodes": [ { "name": "stage:active" }, { "name": "stage:blocked" } ] },
                        "milestone": null
                      }
                    ]
                  },
                  "blocked": { "totalCount": 1, "nodes": [] },
                  "bugs": {
                    "totalCount": 7,
                    "nodes": [
                      { "number": 40, "title": "Crash on empty input", "url": "https://github.com/Acme/Alpha/issues/40" },
                      { "number": 41, "title": "Slow refresh", "url": "https://github.com/Acme/Alpha/issues/41" }
                    ]
                  }
                }
              }
            }
            """;
        var owners = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) { ["acme/alpha#12"] = "thread-a" };

        var result = StageBoard.ParseGraphQl("acme/alpha", json, owners);

        Assert.Null(result.Error);
        Assert.NotNull(result.Data);
        var data = result.Data!;
        Assert.Equal("Acme/Alpha", data.NameWithOwner);
        // Four stages, two of them active and one of these blocked too, which the blocked ones that were fetched lack.
        Assert.Equal(2, data.NotStartedCount);
        Assert.Equal(0, data.NotShownCount);
        var more = StageBoard.ParseGraphQl("acme/alpha", json.Replace("\"totalCount\": 2,", "\"totalCount\": 3,"), owners).Data!;
        Assert.Equal((0, 2), (more.NotStartedCount, more.NotShownCount));
        Assert.Equal(7, data.OpenBugCount);
        Assert.Equal(2, data.Bugs.Count);
        Assert.Equal(40, data.Bugs[0].Number);

        var active = Assert.Single(data.Active);
        Assert.Equal(12, active.Number);
        Assert.Equal("Milestone One", active.Milestone);
        Assert.Equal("Finish parser", active.Next);
        Assert.Equal("thread-a", active.OwnerThreadId);
        Assert.Equal(new DateTimeOffset(2026, 12, 20, 10, 30, 0, TimeSpan.Zero), active.LastUpdated);

        var blocked = Assert.Single(data.Blocked);
        Assert.Equal(13, blocked.Number);
        Assert.Null(blocked.Milestone);
        Assert.Equal("Upstream schema", blocked.WaitingFor);
        Assert.Null(blocked.OwnerThreadId);
        Assert.Equal(new DateTimeOffset(2026, 12, 21, 9, 15, 0, TimeSpan.Zero), blocked.LastUpdated);
    }

    [Fact]
    public void Parses_graphql_error_and_invalid_json()
    {
        const string errorJson = """
            {
              "data": { "repository": null },
              "errors": [ { "message": "Could not resolve to a Repository with the name 'acme/private'." } ]
            }
            """;
        var err = StageBoard.ParseGraphQl("acme/private", errorJson, new Dictionary<string, string>());
        Assert.Null(err.Data);
        Assert.Contains("Could not resolve", err.Error);
        var partial = StageBoard.ParseGraphQl("acme/alpha", """{"data":{"repository":{"nameWithOwner":"Acme/Alpha","active":null}},"errors":[{"message":"Timed out"}]}""", new Dictionary<string, string>());
        Assert.Equal("Timed out", partial.Error);

        var broken = StageBoard.ParseGraphQl("acme/private", "{not json", new Dictionary<string, string>());
        Assert.Null(broken.Data);
        Assert.NotNull(broken.Error);
    }

    [Fact]
    public void Parses_state_with_crlf_fences_missing_section_and_missing_updated()
    {
        const string crlfWithFence =
            "## Objective\r\n" +
            "```md\r\n" +
            "## Current state\r\n" +
            "**Next:** Ignored inside fence\r\n" +
            "```\r\n" +
            "## Current state\r\n\r\n" +
            "**Next:** Ship the panel\r\n" +
            "~~~\r\n" +
            "## Not a real heading\r\n" +
            "**Next:** Also ignored\r\n" +
            "~~~\r\n" +
            "**Waiting for:** Review\r\n" +
            "**Updated:** 2026-12-25 14:05 UTC\r\n" +
            "## Criteria\r\n" +
            "**Next:** Outside section\r\n";

        var parsed = StageBoard.ParseState(crlfWithFence);
        Assert.Equal("Ship the panel", parsed.Next);
        Assert.Equal("Review", parsed.WaitingFor);
        Assert.Equal(new DateTimeOffset(2026, 12, 25, 14, 5, 0, TimeSpan.Zero), parsed.Updated);

        var missing = StageBoard.ParseState("## Objective\nNo state section here.\n");
        Assert.Null(missing.Next);
        Assert.Null(missing.WaitingFor);
        Assert.Null(missing.Updated);

        var noUpdated = StageBoard.ParseState("## Current state\n**Next:** Keep going\n");
        Assert.Equal("Keep going", noUpdated.Next);
        Assert.Null(noUpdated.Updated);
    }

    [Fact]
    public void Stale_boundary_is_exact_three_days()
    {
        var now = new DateTimeOffset(2026, 12, 26, 12, 0, 0, TimeSpan.Zero);
        var justUnder = now.AddDays(-3).AddSeconds(1);
        var exact = now.AddDays(-3);
        var fourDays = now.AddDays(-4).AddHours(-2);

        Assert.False(StageBoard.IsStale(justUnder, now));
        Assert.True(StageBoard.IsStale(exact, now));
        Assert.Equal("No update for 3 days", StageBoard.FormatStale(exact, now));
        Assert.Equal("No update for 4 days", StageBoard.FormatStale(fourDays, now));
    }

    [Fact]
    public void Refresh_window_is_five_minutes()
    {
        var readAt = new DateTimeOffset(2026, 12, 26, 12, 0, 0, TimeSpan.Zero);

        Assert.True(StageBoard.CanRefresh(null, readAt));
        Assert.False(StageBoard.CanRefresh(readAt, readAt));
        Assert.False(StageBoard.CanRefresh(readAt, readAt.AddMinutes(4).AddSeconds(59)));
        Assert.True(StageBoard.CanRefresh(readAt, readAt.AddMinutes(5)));
        Assert.Equal(readAt.AddMinutes(5), StageBoard.NextRefreshAt(readAt));
        Assert.Null(StageBoard.NextRefreshAt(null));

        Assert.Equal("Read 2 min ago", StageBoard.HeaderStatus(false, readAt, allFailed: false, readAt.AddMinutes(2)));
        Assert.Equal("Tried 2 min ago", StageBoard.HeaderStatus(false, readAt, allFailed: true, readAt.AddMinutes(2)));
        Assert.Equal("Reading GitHub…", StageBoard.HeaderStatus(true, null, allFailed: false, readAt));
    }

    [Fact]
    public void GhProblem_strips_duplicate_gh_prefix()
    {
        Assert.Equal("gh: Could not resolve to a Repository", StageBoard.GhProblem(1, "gh: Could not resolve to a Repository\nmore"));
        Assert.Equal("gh: network down", StageBoard.GhProblem(1, "network down"));
        Assert.Equal("Not logged in to GitHub (run gh auth login)", StageBoard.GhProblem(4, "To get started with GitHub CLI, please run: gh auth login"));
        Assert.Equal("gh is not installed or not on PATH", StageBoard.GhProblem(null, ""));
        Assert.Equal("GitHub did not answer within 20 s", StageBoard.GhProblem(null, "", timedOut: true));
    }

    [Fact]
    public void Stages_icon_is_shell_only_and_valid_wpf_geometry()
    {
        var icon = Icons.Find("stages");
        Assert.NotNull(icon);
        Assert.DoesNotContain(Icons.All, i => i.Name == "stages");
        foreach (var part in icon!.Parts.OfType<IconPath>())
            Assert.NotNull(System.Windows.Media.Geometry.Parse(SvgPath.ToWpf(part.D)));
    }

    [Fact]
    public void Only_https_github_urls_are_accepted()
    {
        Assert.True(StageBoard.IsGitHubUrl("https://github.com/acme/alpha/issues/12"));
        Assert.False(StageBoard.IsGitHubUrl("http://github.com/acme/alpha/issues/12"));
        Assert.False(StageBoard.IsGitHubUrl("https://evil.example/github.com/acme/alpha/issues/12"));
        Assert.False(StageBoard.IsGitHubUrl("https://user@github.com/acme/alpha/issues/12"));
        Assert.False(StageBoard.IsGitHubUrl("https://github.com:8443/acme/alpha/issues/12"));
        Assert.False(StageBoard.IsGitHubUrl("file:///C:/Windows/notepad.exe"));
        Assert.False(StageBoard.IsGitHubUrl(""));
    }

    [Fact]
    public void Reads_each_repository_once_in_five_minutes_and_only_for_a_pane_on_screen()
    {
        var root = Directory.CreateTempSubdirectory("reframe-stages-").FullName;
        try
        {
            foreach (var name in new[] { "alpha", "beta", "gamma", "delta", "epsilon" })
                File.WriteAllText(Path.Combine(root, name + ".json"), $$"""{"issue":"acme/{{name}}#1","owner_epoch":1}""");
            var start = new DateTimeOffset(2026, 12, 26, 12, 0, 0, TimeSpan.Zero);
            var now = start;
            var begun = new List<string>();
            var answers = new Dictionary<string, TaskCompletionSource<StageRepoResult>>();
            var reads = new StageReads
            {
                Now = () => now,
                Fetch = (repo, _, _) =>
                {
                    lock (begun)
                    {
                        begun.Add(repo);
                        return (answers[repo] = new(TaskCreationOptions.RunContinuationsAsynchronously)).Task;
                    }
                },
            };
            var (first, second) = (true, false);
            reads.Add(() => first);
            reads.Add(() => second);
            int Begun() { lock (begun) return begun.Count; }
            void Answer(string repo, StageRepoResult result) { lock (begun) answers[repo].SetResult(result); }
            StageRepoResult Good(string repo) => new(new StageRepoData(repo, [], [], 2, 0, []), null);

            OnDispatcher(async () =>
            {
                async Task Until(Func<bool> done)
                {
                    for (var i = 0; i < 500 && !done(); i++) await Task.Delay(10);
                    Assert.True(done());
                }

                var refresh = reads.RefreshAsync(root);
                await Until(() => Begun() == StageBoard.MaxConcurrency);
                // Hidden: what was begun is finished, nothing else is begun.
                first = false;
                foreach (var repo in begun.ToList()) Answer(repo, Good(repo));
                await refresh;
                Assert.Equal(3, Begun());
                Assert.Equal(3, reads.Snapshots.Count);
                Assert.Null(reads.NextAt);

                // Another window's pane: only the two that are left.
                now = start.AddMinutes(1);
                second = first = true;
                refresh = reads.RefreshAsync(root);
                await Until(() => Begun() == 5);
                foreach (var repo in begun.Skip(3).ToList()) Answer(repo, Good(repo));
                await refresh;
                Assert.Equal(5, begun.Distinct().Count());
                Assert.Equal(start, reads.LastAttemptAt);
                Assert.Equal(start.AddMinutes(5), reads.NextAt);
                now = start.AddMinutes(4);
                await reads.RefreshAsync(root);
                Assert.Equal(5, Begun());

                // A failed read keeps what was read before, with its age.
                now = start.AddMinutes(5);
                refresh = reads.RefreshAsync(root);
                await Until(() => Begun() == 8);
                foreach (var repo in begun.Skip(5).ToList()) Answer(repo, new StageRepoResult(null, "Offline"));
                await refresh;
                var failed = reads.Snapshots.First(s => s.Error is not null);
                Assert.Equal(2, failed.Data!.NotStartedCount);
                Assert.Equal(start, failed.ReadAt);
                Assert.Equal("⚠ Offline — showing what was read 5 min ago", StageBoard.RepoErrorLine(failed, now));

                reads.End();
                now = start.AddMinutes(20);
                await reads.RefreshAsync(root);
                Assert.Equal(8, Begun());
            });
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    /// <summary>Runs <paramref name="work"/> on a thread with a dispatcher, as the windows do.</summary>
    static void OnDispatcher(Func<Task> work)
    {
        Exception? failure = null;
        var thread = new Thread(() =>
        {
            var dispatcher = System.Windows.Threading.Dispatcher.CurrentDispatcher;
            SynchronizationContext.SetSynchronizationContext(new System.Windows.Threading.DispatcherSynchronizationContext(dispatcher));
            dispatcher.InvokeAsync(async () =>
            {
                try
                {
                    await work();
                }
                catch (Exception e)
                {
                    failure = e;
                }
                dispatcher.InvokeShutdown();
            });
            System.Windows.Threading.Dispatcher.Run();
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        Assert.Null(failure);
    }

    [Fact]
    public void Stages_pane_draws_empty_and_populated_states_with_theme()
    {
        Exception? failure = null;
        var thread = new Thread(() =>
        {
            var root = Directory.CreateTempSubdirectory("reframe-stages-ui-").FullName;
            try
            {
                if (Application.Current is null)
                {
                    var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
                    foreach (var part in new[] { "Tokens", "Controls", "Forms" })
                        app.Resources.MergedDictionaries.Add(new ResourceDictionary
                        {
                            Source = new Uri($"pack://application:,,,/Reframe.Shell;component/Theme/{part}.xaml"),
                        });
                }

                var now = new DateTimeOffset(2026, 12, 26, 12, 0, 0, TimeSpan.Zero);
                var reads = new StageReads
                {
                    Now = () => now,
                    Fetch = (repo, _, _) => Task.FromResult(new StageRepoResult(
                        new StageRepoData(
                            "Acme/Alpha",
                            [
                                new StageItem(10, "Active stage", "https://github.com/Acme/Alpha/issues/10", "M1", "Finish tests", null, now.AddDays(-4), "thread-1"),
                                new StageItem(11, "Orphan stage", "https://github.com/Acme/Alpha/issues/11", null, null, null, now.AddHours(-2), "gone-thread"),
                            ],
                            [new StageItem(12, "Blocked stage", "https://github.com/Acme/Alpha/issues/12", null, null, "CI", now.AddHours(-1), null)],
                            3,
                            2,
                            [new StageBug(99, "Example bug", "https://github.com/Acme/Alpha/issues/99")]),
                        null)),
                };
                var pane = new StagesPane(reads)
                {
                    StagesDir = () => root,
                    OnScreen = () => true,
                    ThreadName = id => id == "thread-1" ? "Worker One" : null,
                    CanShow = id => id == "thread-1",
                };

                var dispatcher = System.Windows.Threading.Dispatcher.CurrentDispatcher;
                SynchronizationContext.SetSynchronizationContext(new System.Windows.Threading.DispatcherSynchronizationContext(dispatcher));
                static void RunOnDispatcher(Task task)
                {
                    var frame = new System.Windows.Threading.DispatcherFrame();
                    task.ContinueWith(_ => frame.Continue = false, TaskScheduler.Default);
                    System.Windows.Threading.Dispatcher.PushFrame(frame);
                    task.GetAwaiter().GetResult();
                }

                RunOnDispatcher(pane.RefreshAsync());
                pane.Measure(new Size(1280, 760));
                pane.Arrange(new Rect(0, 0, 1280, 760));

                File.WriteAllText(Path.Combine(root, "thread-1.json"), """{"issue":"acme/alpha#10","owner_epoch":1}""");
                now = now.AddMinutes(6);
                RunOnDispatcher(pane.RefreshAsync());
                pane.Measure(new Size(1280, 760));
                pane.Arrange(new Rect(0, 0, 1280, 760));
                Assert.True(pane.Page.ActualHeight > 100);

                // Also verify the visual capture fixture parses and draws cleanly.
                var fixturePath = Path.Combine(TokenTestsRoot.Root, "tools", "visual", "fixtures", "stages.json");
                var fixtureNode = System.Text.Json.Nodes.JsonNode.Parse(File.ReadAllText(fixturePath))!["stages"]!.AsObject();
                var (fixtureSnapshots, fixtureThreads, attemptMinutesAgo) = MainWindow.ParseStagesFixture(fixtureNode, now);
                pane.ThreadName = id => fixtureThreads.GetValueOrDefault(id);
                pane.CanShow = id => fixtureThreads.ContainsKey(id);
                pane.SetFixtureData(fixtureSnapshots, now.AddMinutes(-attemptMinutesAgo), now);
                pane.Measure(new Size(1280, 760));
                pane.Arrange(new Rect(0, 0, 1280, 760));
                Assert.True(pane.Page.ActualHeight > 200);
                pane.Close();
            }
            catch (Exception e)
            {
                failure = e;
            }
            finally
            {
                Directory.Delete(root, true);
            }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        Assert.Null(failure);
    }
}
