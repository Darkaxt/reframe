using System.Text.Json.Nodes;
using Reframe.Shell;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class AgentStageSessionTests
{
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task OriginalIsRememberedBeforeRosterAndStageRefusalDoesNotRemoveIt(bool publish)
    {
        var state = AppState.CreateDefault();
        var record = new SessionRecord
        {
            Id = "original", Cwd = @"D:\checkout", ClaudeSessionId = Guid.NewGuid().ToString(),
            Launch = new() { UseRustAgent = true },
        };
        var hostConversation = Guid.NewGuid().ToString();
        var order = new List<string>();
        var log = new List<string>();

        await ShellController.RememberFreshAgentAsync(state, record, () =>
        {
            order.Add("openFresh");
            Assert.Empty(state.Sessions);
            ShellController.AdoptFreshAgentConversation(record, new JsonObject { ["conversation"] = hostConversation });
            return Task.FromResult(true);
        }, () => ShellController.PublishAndBindStageAsync(() =>
        {
            order.Add("roster");
            Assert.Same(record, state.Sessions[record.Id]);
            Assert.Equal(hostConversation, state.Sessions[record.Id].ClaudeSessionId);
            return publish;
        }, () =>
        {
            order.Add("bindStage");
            return Task.FromResult<JsonNode?>(new JsonObject { ["available"] = false, ["error"] = "writer in use" });
        }, log.Add));

        Assert.Equal(publish ? new[] { "openFresh", "roster", "bindStage" } : new[] { "openFresh", "roster" }, order);
        Assert.Contains(publish ? "writer in use" : "roster could not be published", Assert.Single(log));
        Assert.Same(record, state.Sessions[record.Id]);
        Assert.Equal(hostConversation, record.ClaudeSessionId);
    }

    [Fact]
    public async Task AHostWithoutAValidFreshConversationCannotPublishTheProvisionalIdentity()
    {
        var state = AppState.CreateDefault();
        var record = new SessionRecord { Id = "original", ClaudeSessionId = Guid.NewGuid().ToString() };
        await Assert.ThrowsAsync<IOException>(() => ShellController.RememberFreshAgentAsync(state, record, () =>
        {
            ShellController.AdoptFreshAgentConversation(record, new JsonObject { ["conversation"] = "not-a-uuid" });
            return Task.FromResult(true);
        }, () => throw new InvalidOperationException("Binding must not run")));
        Assert.Empty(state.Sessions);
    }
}
