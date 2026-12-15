using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class OrphanCronJobsTests
{
    const string Gone = "1362bdcd-801a-4e57-b521-3b176d90437f";

    static string Jobs(params string[] prompts) => new JsonObject
    {
        ["tasks"] = new JsonArray([.. prompts.Select((p, i) => (JsonNode)new JsonObject { ["id"] = $"j{i}", ["cron"] = "7,27,47 * * * *", ["prompt"] = p, ["recurring"] = true })]),
        ["other"] = "kept",
    }.ToJsonString();

    [Fact]
    public void Removes_only_the_jobs_the_gone_thread_made()
    {
        var text = Jobs($"[Reframe: a scheduled job of the thread {Gone}]\nRun a health checkpoint",
            "[Reframe: a scheduled job of the thread aaaa]\nmine", "untagged");
        var (kept, removed) = OrphanCronJobs.Without(text, Gone);
        Assert.Equal(new[] { "j0" }, removed);
        var tasks = JsonNode.Parse(kept!)!["tasks"]!.AsArray();
        Assert.Equal(new[] { "j1", "j2" }, tasks.Select(t => (string)t!["id"]!));
        Assert.Equal("kept", (string)JsonNode.Parse(kept!)!["other"]!);
    }

    [Fact]
    public void Leaves_the_file_alone_without_such_a_job_or_when_it_cannot_be_read()
    {
        foreach (var text in new[] { Jobs("untagged"), "not json", """{"tasks":"x"}""" })
        {
            var (kept, removed) = OrphanCronJobs.Without(text, Gone);
            Assert.Null(kept);
            Assert.Empty(removed);
        }
    }
}
