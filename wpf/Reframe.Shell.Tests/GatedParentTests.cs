using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

static class GatedParentTests
{
    /// <summary>Reframe was started from a thread whose page route works, and a new thread's own page file is held: planned by
    /// the running host and written by the shell, the new thread has neither that thread's route nor one of its own.</summary>
    public static async Task IsNotSpokenForByItsParentAsync(HostConnection connection, string profile, string runtime)
    {
        var hooks = connection.Welcome.Hooks!;
        var (folder, parents) = (Path.Combine(profile, "hooks"), Path.Combine(profile, "hooks", "parent-pages.txt"));
        Directory.CreateDirectory(folder);
        File.WriteAllText(parents, $"http://127.0.0.1:{hooks.Port}/hook/parent/SalesPage\n{hooks.Token}\n");
        var claude = Path.Combine(profile, "claude.exe");
        File.WriteAllText(claude, "");
        var gate = Path.Combine(runtime, "page-gate");
        foreach (var parentGate in new[] { gate, Path.Combine(Path.GetDirectoryName(runtime)!, "shell-rust-parent", "page-gate") })
        {
            var env = new Dictionary<string, string>
            {
                ["USERPROFILE"] = profile, ["Path"] = $@"{parentGate};C:\tools\page-gate;C:\w", ["REFRAME_PAGES"] = parents, ["REFRAME_SESSION"] = "parent",
            };
            var record = new SessionRecord { Id = "child", ClaudeSessionId = "c1", Cwd = profile };
            var input = SpawnPlans.Input(record, "new", null, env, profile, folder, hooks, claude, null, false, null);
            var plan = SpawnPlans.Parse(await connection.CallAsync("launch", "spawnPlan", input));
            Assert.True(plan.Ok, plan.Error);
            Assert.Equal($@"{gate};C:\tools\page-gate;C:\w", (string?)plan.Env["Path"]);
            var own = Path.Combine(folder, "child-pages.txt");
            Assert.Equal(own, (string?)plan.Env["REFRAME_PAGES"]);

            using var held = new FileStream(own, FileMode.OpenOrCreate, FileAccess.Read, FileShare.None);
            Assert.Single(await SpawnFiles.WriteAsync(plan));
            Assert.Equal(@"C:\tools\page-gate;C:\w", (string?)plan.Env["Path"]);
            Assert.False(plan.Env.ContainsKey("REFRAME_PAGES"));
            Assert.Equal("child", (string?)plan.Env["REFRAME_SESSION"]);
            Assert.DoesNotContain("parent", plan.Env.ToJsonString());
        }
    }
}
