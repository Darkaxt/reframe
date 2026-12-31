using System.Text;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class AgentHistoryNavigationTests
{
    const string Id = "a420aa10-3046-4804-b374-c5fac986b7b2";

    [Fact]
    public void ReversedRepliesAndQueuedModalDecisionsCannotClaimNewGeneration()
    {
        var generation = new AgentHistoryGeneration();
        var older = generation.Advance();
        var newer = generation.Advance();
        Assert.True(generation.Accepts(newer));
        Assert.False(generation.Accepts(older));
        generation.Close();
        Assert.False(generation.Accepts(newer));
    }

    [Fact]
    public void ExactHistoryQueryPreservesTitlesAndNormalizesLegacyUuidFiles()
    {
        Assert.Equal("Build the Windows client", AgentHistoryQuery.Parse("\"Build the Windows client\""));
        Assert.Equal(Id, AgentHistoryQuery.Parse($"\"{Id}.jsonl\""));
        Assert.Equal("non-uuid.jsonl", AgentHistoryQuery.Parse("non-uuid.jsonl"));
    }

    [Fact]
    public void HistoryScopeDoesNotBecomeTitleOrLegacyWorkingDirectory()
    {
        Assert.Equal(new AgentHistoryArguments("all", Id, null, false, false),
            AgentHistoryArguments.Parse("/replay", $"{Id}.jsonl --all"));
        Assert.Equal(new AgentHistoryArguments("current", "Build --all", null, false, false),
            AgentHistoryArguments.Parse("/replay", "--current \"Build --all\""));
        Assert.Equal(new AgentHistoryArguments("all", "", null, false, false),
            AgentHistoryArguments.Parse("/resume", "--all"));
        Assert.Equal(new AgentHistoryArguments("all", Id, null, false, false),
            AgentHistoryArguments.Parse("/resume", $"{Id} --all"));
        Assert.Equal(new AgentHistoryArguments("current", Id, @"C:\My  Work", false, false),
            AgentHistoryArguments.Parse("/resume", $"{Id} C:\\My  Work --current"));
        Assert.Equal(new AgentHistoryArguments("all", "", null, true, false),
            AgentHistoryArguments.Parse("/sessions", "--archived --all"));
        Assert.True(AgentHistoryArguments.Parse("/sessions", "--current --limit 3")!.LegacyList);
    }

    [Fact]
    public void BranchArgumentsKeepDefaultNameAndBeforeDistinct()
    {
        Assert.Equal(new AgentBranchArguments(), AgentBranchArguments.Parse(""));
        Assert.Equal(new AgentBranchArguments(Name: "Next draft"), AgentBranchArguments.Parse("Next draft"));
        Assert.Equal(new AgentBranchArguments(Name: Id), AgentBranchArguments.Parse($"--name {Id}"));
        Assert.Equal(new AgentBranchArguments(At: Id, Before: true), AgentBranchArguments.Parse($"{Id} --before"));
        Assert.Null(AgentBranchArguments.Parse("Draft --before"));
        Assert.True(AgentWorktreeCommands.IsHistoryCommand("/fork Next draft"));
    }

    [Theory]
    [InlineData(Id)]
    [InlineData("A420AA1030464804B374C5FAC986B7B2")]
    [InlineData("{" + Id + "}")]
    [InlineData("urn:uuid:" + Id)]
    public void BranchUuidFormsSelectExplicitCutUnlessNamed(string token)
    {
        Assert.Equal(new AgentBranchArguments(At: Id), AgentBranchArguments.Parse(token));
        Assert.Equal(new AgentBranchArguments(At: Id, Before: true), AgentBranchArguments.Parse($"{token} --before"));
        Assert.Equal(new AgentBranchArguments(Name: token), AgentBranchArguments.Parse($"--name {token}"));
        Assert.Null(AgentBranchArguments.Parse($"{token} unintended-title"));
    }

    [Theory]
    [InlineData("(" + Id + ")")]
    [InlineData("URN:UUID:" + Id)]
    public void NonRustUuidFormsRemainLiteralTitles(string token) =>
        Assert.Equal(new AgentBranchArguments(Name: token), AgentBranchArguments.Parse(token));

    [Fact]
    public void ReplayFragmentOffsetsUseUtf8AndCompletedPartCanHaveSuccessor()
    {
        var chunk = new string('é', 4095) + "A";
        AgentReplayBoundary? previous = null;
        var assembled = new StringBuilder();
        for (var index = 0; index < 9; index++)
        {
            var fragment = new AgentReplayFragment(4, 0, "toolUse", index * 8191, chunk, index == 8);
            Assert.True(fragment.Follows(previous, 4));
            previous = fragment.Boundary;
            assembled.Append(fragment.Text);
        }
        Assert.Equal(73719, Encoding.UTF8.GetByteCount(assembled.ToString()));
        Assert.True(new AgentReplayFragment(4, 1, "toolResult", 0, "OK", true).Follows(previous, 4));
        Assert.False(new AgentReplayFragment(5, 1, "toolResult", 0, "OK", true).Follows(previous, 4));
        Assert.False(new AgentReplayFragment(4, 0, "toolUse", 4096, chunk, false)
            .Follows(new AgentReplayFragment(4, 0, "toolUse", 0, chunk, false).Boundary, 4));
    }
}
