using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class AgentSettingsChangeTests
{
    static LaunchOptions Before() => new() { UseRustAgent = true, Provider = "chatgpt", Model = "old", Effort = "low" };

    [Fact]
    public async Task The_release_is_requested_at_once_with_the_new_settings_in_place()
    {
        var launch = Before();
        var reply = new TaskCompletionSource<string?>();
        (string?, string?) seen = default;
        var change = AgentSettingsChange.ApplyAsync(launch, "new", null, () =>
        {
            seen = (launch.Model, launch.Effort);
            return reply.Task;
        });

        // Before anything was awaited: a message sent now follows the release and carries the new settings.
        Assert.Equal("new", seen.Item1);
        Assert.Null(seen.Item2);
        Assert.False(change.IsCompleted);
        reply.SetResult(null);
        Assert.Null(await change);
        Assert.Equal("new", launch.Model);
        Assert.Null(launch.Effort);
    }

    [Fact]
    public async Task An_unconfirmed_release_restores_the_settings_and_is_not_a_success()
    {
        var launch = Before();
        var result = await AgentSettingsChange.ApplyAsync(launch, "new", "high", () => Task.FromResult<string?>("busy"));

        Assert.StartsWith("not changed:", result);
        Assert.Contains("busy", result);
        Assert.Equal("old", launch.Model);
        Assert.Equal("low", launch.Effort);
    }

    [Fact]
    public async Task A_failed_release_does_not_undo_settings_written_meanwhile()
    {
        var launch = Before();
        var result = await AgentSettingsChange.ApplyAsync(launch, "new", "high", () =>
        {
            launch.Model = "newer";
            return Task.FromResult<string?>("busy");
        });

        Assert.StartsWith("not changed:", result);
        Assert.Equal("newer", launch.Model);
        Assert.Equal("high", launch.Effort);
    }

    [Fact]
    public void Only_true_confirms_the_release()
    {
        Assert.Null(AgentSettingsChange.Problem(JsonNode.Parse("true")));
        foreach (var reply in new[] { "false", "null", "1", "\"true\"", "{}" })
            Assert.NotNull(AgentSettingsChange.Problem(JsonNode.Parse(reply)));
    }

    static AgentResourceSuggestionsResult Result(string state, string? text, params string[] failed) =>
        new(state, [], text, 12, 2, 1, failed);

    [Fact]
    public void An_empty_match_is_named_despite_the_general_text_of_the_host()
    {
        var header = AgentResourceCompletion.Header(Result("ready", "Prepared for your next message: 12 MCP resources of 2 servers.", "bad"));

        Assert.StartsWith("no matching resources", header);
        Assert.Contains("1 not offered", header);
        Assert.Contains("failed: bad", header);
        Assert.DoesNotContain("Prepared for your next message", header);
    }

    [Fact]
    public void A_changed_or_missing_preparation_is_not_shown_as_an_empty_match()
    {
        var changed = AgentResourceCompletion.Header(Result("changed", "The prepared MCP resource list changed.", "bad"));
        Assert.StartsWith("MCP resources updated", changed);
        Assert.Contains("failed: bad", changed);
        Assert.EndsWith("The prepared MCP resource list changed.", changed);

        Assert.Equal("No MCP resources prepared. /mcp prepare", AgentResourceCompletion.Header(Result("none", "No MCP resources prepared. /mcp prepare")));
        Assert.StartsWith("No prepared MCP resources", AgentResourceCompletion.Header(Result("none", null)));
    }
}
