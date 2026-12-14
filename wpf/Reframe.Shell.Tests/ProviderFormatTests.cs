using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ProviderFormatTests
{
    const string AgyParent = "33333333-3333-4333-8333-333333333333";
    const string AgyChild = "44444444-4444-4444-8444-444444444444";
    static string ClaudeTranscript => Fixture("claude", "transcript.jsonl");
    static string AgyTranscript => Fixture("agy", "brain", AgyChild, ".system_generated", "logs", "transcript_full.jsonl");

    static string Fixture(params string[] path)
    {
        for (var directory = new DirectoryInfo(AppContext.BaseDirectory); directory is not null; directory = directory.Parent)
            if (File.Exists(Path.Combine(directory.FullName, "package.json")))
                return Path.Combine([directory.FullName, "fixtures", "formats", .. path]);
        throw new DirectoryNotFoundException("Reframe's repository root (package.json) was not found above " + AppContext.BaseDirectory);
    }

    [Fact]
    public void Claude_status_line_reads_model_effort_and_quota_windows()
    {
        var payload = JsonNode.Parse(File.ReadAllText(Fixture("claude", "hooks", "StatusLine.json")));
        Assert.Equal(new ModelInUse("Example Model", "high"), ModelBadge.FromStatusLine(payload));
        Assert.Contains("Claude Code 0.0.1 is not among", new ProviderFormats().ClaudeStatusLineNotice(payload));
        var board = new QuotaBoard();
        Assert.True(board.ApplyStatusLine(payload?["rate_limits"], 1893450000000));
        var quota = Assert.Single(board.Shown);
        Assert.Equal("claude", quota.Source);
        Assert.Collection(quota.Windows,
            window => Assert.Equal(new QuotaWindow("five_hour", 300, 24.5, 1893456000000), window),
            window => Assert.Equal(new QuotaWindow("seven_day", 10080, 13, 1893974400000), window));
    }

    [Fact]
    public void Claude_transcript_reads_chat_text_and_links_tool_result_to_call()
    {
        var model = new TranscriptModel();
        model.Append(File.ReadLines(ClaudeTranscript));
        Assert.Equal(0, model.MalformedLines);
        Assert.Equal("Read the sample inventory.", Assert.IsType<UserMessageItem>(model.Items[0]).Text);
        Assert.Equal("I will check the inventory.", Assert.IsType<AssistantTextItem>(model.Items[1]).Text);
        var call = Assert.Single(Assert.IsType<ToolGroupItem>(model.Items[2]).Calls);
        Assert.Equal("toolu_example_read", call.Id);
        Assert.Equal("Read", call.Name);
        Assert.Equal("C:/Users/user/project/inventory.txt", call.Summary);
        Assert.Equal("Three blue tiles.", call.Result);
        Assert.False(call.IsPending);
    }

    [Fact]
    public void Claude_transcript_reads_model_effort_usage_and_compaction_records()
    {
        var path = ClaudeTranscript;
        Assert.Equal("claude-example-1", ClaudeRegistry.LastModelIn(path));
        Assert.Equal(new ModelInUse("claude-example-1", "medium"), ModelBadge.FromTranscriptTail(File.ReadAllText(path)));
        var lines = File.ReadAllLines(path);
        var model = new TranscriptModel();
        model.Append(lines);
        Assert.Collection(model.Items.OfType<CompactionItem>(),
            item => Assert.Equal("Inventory checked.", item.Text),
            item => Assert.Equal("Conversation compacted", item.Text),
            item => Assert.Equal("The sample inventory contains three blue tiles.", item.Text));
        Assert.Equal(551L, ContextFill.FromLines(lines.Take(4), 1000)?.Tokens);
        Assert.Equal(200L, ContextFill.Read(path, 1000)?.Tokens);
    }

    [Fact]
    public void Claude_opened_thread_reads_first_prompt_tool_only_reply_and_api_error_flag()
    {
        var lines = File.ReadAllLines(ClaudeTranscript);
        Assert.Equal("Read the sample inventory.", OpenedThreadCheck.FirstPrompt(lines));
        Assert.Equal((OpenedThreadState.Working, (string?)null), OpenedThreadCheck.Check(lines.Take(2)));
        Assert.Equal((OpenedThreadState.Working, (string?)null), OpenedThreadCheck.Check(lines.Skip(2).Take(1)));
        Assert.Equal((OpenedThreadState.Failed, "The sample endpoint refused the request."), OpenedThreadCheck.Check(lines.TakeLast(1)));
    }

    [Fact]
    public void Agy_transcript_finds_the_sub_conversation_and_its_parent()
    {
        var home = Fixture("agy");
        Assert.Equal(AgyTranscript, Antigravity.TranscriptFile(AgyChild, home));
        Assert.Equal(AgyParent, Antigravity.StartedBy(AgyChild, home));
        Assert.Equal(AgyChild, Assert.Single(Antigravity.SubConversations(AgyParent, home)));
    }

    [Fact]
    public void Agy_transcript_reads_model_chat_text_and_tool_failure()
    {
        var path = AgyTranscript;
        Assert.Equal("gemini-example-high", ClaudeRegistry.LastModelIn(path));
        var model = new TranscriptModel();
        model.Append(File.ReadLines(path));
        Assert.Equal(0, model.MalformedLines);
        Assert.Collection(model.Items,
            item => Assert.Equal("Read the sample inventory.", Assert.IsType<UserMessageItem>(item).Text),
            item => Assert.Equal("I will look for the inventory.", Assert.IsType<AssistantTextItem>(item).Text),
            item =>
            {
                var call = Assert.Single(Assert.IsType<ToolGroupItem>(item).Calls);
                Assert.Equal("agy-2-0", call.Id);
                Assert.Equal("2030-01-02T00:00:02Z", call.Timestamp);
                Assert.Equal("Read", call.Name);
                Assert.Equal("C:/Users/user/project/inventory.txt", call.Summary);
                Assert.True(call.IsError);
                Assert.Equal("Sample file not found\nNo file named inventory.txt.", call.Result);
            });
    }

    [Fact]
    public void Client_version_notice_skips_checked_and_unknown_versions_and_reports_others_once_per_client()
    {
        var formats = new ProviderFormats();
        Assert.Null(formats.Notice(agy: false, "2.1.336.0"));
        Assert.Null(formats.Notice(agy: true, "1.5.25"));
        Assert.Null(formats.Notice(agy: true, null));
        Assert.Null(formats.Notice(agy: true, "not a version"));
        Assert.Contains("Claude Code 2.1.337 is newer", formats.Notice(agy: false, "2.1.337.0"));
        Assert.Null(formats.Notice(agy: false, "2.1.337"));
        Assert.Contains("Antigravity CLI 2.1.337 is newer", formats.Notice(agy: true, "2.1.337"));
        Assert.Null(formats.Notice(agy: true, "2.1.337"));
        Assert.Contains("Claude Code 2.1.335 is not among", formats.Notice(agy: false, "2.1.335"));
    }
}
