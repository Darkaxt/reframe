using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ThreadLimitsTests
{
    static Dictionary<string, SessionRecord> Sessions(params (string Id, string? OpenedBy)[] threads) =>
        threads.ToDictionary(t => t.Id, t => new SessionRecord { Id = t.Id, OpenedBy = t.OpenedBy });

    [Fact]
    public void Threads_opening_threads_stop_three_levels_down()
    {
        var sessions = Sessions(("user", null), ("a", "user"), ("b", "a"), ("c", "b"));
        Assert.Equal(0, ThreadLimits.Depth("user", sessions));
        Assert.Equal(3, ThreadLimits.Depth("c", sessions));
        Assert.Null(ThreadLimits.Refusal("b", sessions, _ => false));
        Assert.Contains("levels", ThreadLimits.Refusal("c", sessions, _ => false));
        // One the user moved to the top level counts as his own: it may open its auditor.
        sessions["c"].SidebarParent = "";
        Assert.Equal(0, ThreadLimits.Depth("c", sessions));
        Assert.Null(ThreadLimits.Refusal("c", sessions, _ => false));
        // An opener that is gone, or a loop left by a changed opener, ends the count.
        Assert.Equal(0, ThreadLimits.Depth("x", Sessions(("x", "gone"))));
        Assert.Equal(1, ThreadLimits.Depth("p", Sessions(("p", "q"), ("q", "p"))));
    }

    [Fact]
    public void A_thread_runs_at_most_six_threads_it_opened()
    {
        var threads = new List<(string, string?)> { ("lead", null) };
        for (var n = 0; n < 8; n++) threads.Add(($"w{n}", "lead"));
        var sessions = Sessions([.. threads]);
        Assert.Null(ThreadLimits.Refusal("lead", sessions, id => id is "w0" or "w1" or "w2"));
        Assert.Contains("at most 6", ThreadLimits.Refusal("lead", sessions, id => id.StartsWith('w') && id != "w7" && id != "w6"));
    }

    [Fact]
    public void At_most_three_workers_of_a_thread_work_at_a_time()
    {
        var sessions = Sessions(("lead", null), ("a", "lead"), ("b", "lead"), ("c", "lead"), ("service", "lead"));
        foreach (var id in new[] { "a", "b", "c" }) sessions[id].Role = "worker";
        Assert.Contains("at most 3", ThreadLimits.WorkerRefusal("lead", sessions, _ => true, []));
        // One that stopped leaves its place, which one being opened takes; the service thread never counts.
        Assert.Null(ThreadLimits.WorkerRefusal("lead", sessions, r => r.Id != "c", []));
        Assert.Contains("at most 3", ThreadLimits.WorkerRefusal("lead", sessions, r => r.Id != "c", ["d"]));
        // One that runs before its opening has finished counts once.
        Assert.Null(ThreadLimits.WorkerRefusal("lead", sessions, r => r.Id != "c", ["b"]));
        // Moved to the top level it is no longer this thread's.
        sessions["a"].SidebarParent = "";
        Assert.Null(ThreadLimits.WorkerRefusal("lead", sessions, _ => true, []));
    }

    [Fact]
    public void Names_the_busy_threads_editing_a_repository_the_prompt_names()
    {
        static string? Root(string path) =>
            path.StartsWith(@"D:\Projects\App", StringComparison.OrdinalIgnoreCase) ? @"D:\Projects\App"
            : path.StartsWith(@"D:\Projects\Other", StringComparison.OrdinalIgnoreCase) ? @"D:\Projects\Other" : null;
        var overlaps = RepoOverlap.Overlaps(@"Edit D:/Projects/App/src/x.cs, then run the tests (D:\Notes\readme.md).",
            [("worker", [@"D:\Projects\App\src\y.cs", @"D:\Projects\App\README.md"]), ("other", [@"D:\Projects\Other\a.cs"])],
            path => Root(path.Replace('/', '\\')));
        Assert.Equal([("worker", @"D:\Projects\App")], overlaps);
        Assert.Contains("\"worker\"", RepoOverlap.Advice("new", overlaps));
        Assert.Empty(RepoOverlap.Overlaps("no paths here", [("worker", [@"D:\Projects\App\y.cs"])], Root));
    }

    [Fact]
    public void Reads_the_files_a_transcripts_edit_calls_changed()
    {
        string[] lines =
        [
            """{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"D:\\P\\a.cs"}},{"type":"tool_use","name":"Read","input":{"file_path":"D:\\P\\b.cs"}}]}}""",
            """{"type":"assistant","message":{"content":[{"type":"tool_use","name":"NotebookEdit","input":{"notebook_path":"D:\\P\\n.ipynb"}}]}}""",
            "not json \"tool_use\"",
            """{"type":"user","message":{"content":"hi"}}""",
        ];
        Assert.Equal([@"D:\P\a.cs", @"D:\P\n.ipynb"], RepoOverlap.EditedFiles(lines));
        Assert.Equal([@"D:\P\x", "C:/a/b"], RepoOverlap.PathsIn(@"see D:\P\x, and C:/a/b."));
    }
}
