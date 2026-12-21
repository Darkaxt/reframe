using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>LLM Coordinator's reset and news feed under the quota (usage_feed.rs on the host).</summary>
public class QuotaFeedTests
{
    static JsonNode Usage(string feed) => JsonNode.Parse($$"""{ "providers": [], "feed": {{feed}} }""")!;

    [Fact]
    public void The_feed_is_read_with_its_category_and_only_https_links()
    {
        var feed = Quota.ParseFeed(Usage("""
            [ { "provider": "codex", "category": "usage", "kind": "reset", "title": "ChatGPT limits reset", "link": "https://resets.pro/a", "publishedAt": 1797718871 },
              { "provider": "codex", "category": "news", "title": "Codex limits changed", "link": "http://x", "publishedAt": 1797446166, "description": "More" },
              { "provider": "claude", "title": "", "publishedAt": 1 },
              { "provider": "claude", "title": "no time" } ]
            """))!;

        Assert.Equal(2, feed.Count);
        Assert.False(feed[0].News);
        Assert.Equal("https://resets.pro/a", feed[0].Link);
        Assert.Equal(1797718871000, feed[0].PublishedAt);
        Assert.True(feed[1].News);
        Assert.Null(feed[1].Link);
        Assert.Equal("More", feed[1].Description);
        // An older host sends no feed: nothing to change.
        Assert.Null(Quota.ParseFeed(JsonNode.Parse("""{ "providers": [] }""")));
    }

    [Fact]
    public void Antigravity_items_go_under_its_gemini_heading_when_shown()
    {
        var item = new FeedItem("antigravity", false, "t", null, 0, null);
        Assert.Equal("gemini", Quota.FeedSource(item, ["codex", "gemini"]));
        Assert.Equal("antigravity", Quota.FeedSource(item, ["antigravity"]));
        Assert.Equal("codex", Quota.FeedSource(item with { Provider = "codex" }, ["gemini"]));
    }

    [Fact]
    public void The_board_keeps_the_feed_until_a_read_brings_another()
    {
        var board = new QuotaBoard();
        Assert.True(board.ApplyCoordinator(Usage("""[ { "provider": "codex", "title": "a", "publishedAt": 1 } ]"""), 0));
        Assert.Single(board.Feed);
        Assert.False(board.ApplyCoordinator(Usage("""[ { "provider": "codex", "title": "a", "publishedAt": 1 } ]"""), 0));
        Assert.False(board.ApplyCoordinator(JsonNode.Parse("""{ "providers": [] }"""), 0));
        Assert.Single(board.Feed);
        Assert.True(board.ApplyCoordinator(Usage("[]"), 0));
        Assert.Empty(board.Feed);
    }
}
