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
    public void An_announced_reset_is_pending_until_it_passes_or_a_reset_comes()
    {
        var announced = new FeedItem("codex", false, "ChatGPT reset announced", null, 1_000, "Tomorrow by 4pm PST", "announced", 50_000);
        Assert.Equal(50_000.0, Quota.PendingReset([announced], [], 2_000));
        Assert.Null(Quota.PendingReset([announced], [], 50_000));
        Assert.Null(Quota.PendingReset([announced, new FeedItem("codex", false, "ChatGPT limits reset", null, 3_000, null, "reset")], [], 4_000));
        // A reset before the announcement does not count; an announcement without a time is never pending.
        Assert.Equal(50_000.0, Quota.PendingReset([announced, new FeedItem("codex", false, "older reset", null, 500, null, "reset")], [], 2_000));
        Assert.Null(Quota.PendingReset([announced with { ExpectedAt = null }], [], 2_000));
        var feed = Quota.ParseFeed(Usage("""[ { "provider": "codex", "kind": "announced", "title": "t", "publishedAt": 1, "expectedAt": 2 } ]"""))!;
        Assert.Equal("announced", feed[0].Kind);
        Assert.Equal(2_000.0, feed[0].ExpectedAt);
    }

    [Fact]
    public void A_boost_shows_while_it_runs()
    {
        var feed = Quota.ParseFeed(Usage("""
            [ { "provider": "claude", "kind": "changed", "title": "Claude limits changed", "publishedAt": 10, "multiplier": 2, "boostUntil": 100 } ]
            """))!;
        Assert.Equal(2.0, feed[0].Multiplier);
        Assert.Equal(100_000.0, feed[0].BoostUntil);
        Assert.Same(feed[0], Quota.ActiveBoost(feed, 50_000));
        Assert.Null(Quota.ActiveBoost(feed, 100_000));
        Assert.Null(Quota.ActiveBoost([feed[0] with { BoostUntil = null }], 50_000));
        Assert.Equal("1.5", Quota.Factor(1.5));
        Assert.Equal("2", Quota.Factor(2));
    }

    [Fact]
    public void An_announcement_without_effect_any_more_is_spent()
    {
        const double hour = 3_600_000, day = 24 * hour, week = 7 * day;
        static FeedItem Item(string kind, double at, string title = "t") => new("codex", false, title, null, at, null, kind);
        static QuotaWindow[] WeekFrom(double start) => [new("codex:10080", 10080, 40, start + week)];
        double now = 100 * day;
        var last = Item("reset", now - 17 * hour);
        var announced = Item("announced", now - 40 * hour) with { ExpectedAt = now - 18 * hour };
        var older = Item("reset", now - 2 * day);
        FeedItem[] feed = [last, announced, older];
        // The latest reset counts, also when its window opened only at the next use; what it replaced does not.
        Assert.Equal([false, true, true], feed.Select(i => Quota.Spent(i, feed, WeekFrom(now - 10 * hour), now)));
        Assert.False(Quota.Spent(last, [last], [], now));
        // The next weekly window ends it, or a week without a reading.
        Assert.True(Quota.Spent(older, [older], WeekFrom(now - 12 * hour), now));
        Assert.True(Quota.Spent(older, [older], [], older.PublishedAt + week));
        // Not one whose start is still to come (#904), also for a reset classed as other news.
        Assert.False(Quota.Spent(older, [older], WeekFrom(now + 30 * 60_000), now));
        Assert.True(Quota.Spent(older, [older], WeekFrom(now), now));
        Assert.False(Quota.Spent(Item("other", now - 2 * day, "Holiday Gemini quota reset"), [], WeekFrom(now + 30 * 60_000), now));
        // An announced reset holds until its time, or until a reset comes; without a time only a reset ends it.
        var ahead = Item("announced", now - hour) with { ExpectedAt = now + hour };
        Assert.False(Quota.Spent(ahead, [ahead, older], [], now));
        Assert.True(Quota.Spent(ahead, [ahead], [], now + hour));
        Assert.False(Quota.Spent(ahead with { ExpectedAt = null }, [ahead], [], now + day));
        // Changed limits hold, a boost until its end.
        var boost = Item("changed", now - week) with { Multiplier = 2, BoostUntil = now + day };
        Assert.False(Quota.Spent(boost, [boost, last], WeekFrom(now - hour), now));
        Assert.True(Quota.Spent(boost, [boost], [], now + day));
        Assert.False(Quota.Spent(Item("changed", now - 2 * week), [last], WeekFrom(now - hour), now));
        // Google's own reset comes as other news; news about anything else stays.
        Assert.True(Quota.Spent(Item("other", now - 4 * day, "Holiday Gemini quota reset"), [], WeekFrom(now - 2 * day), now));
        Assert.False(Quota.Spent(Item("other", now - 4 * day, "New models"), [], WeekFrom(now - 2 * day), now));
        // A newer published reset classed as other news retires both an announcement and an earlier reset, unless future-dated (#893).
        var newsReset = Item("other", now - 10 * 60_000, "Holiday Gemini quota reset");
        Assert.True(Quota.Spent(ahead, [ahead, newsReset], [], now));
        Assert.Null(Quota.PendingReset([ahead, newsReset], [], now));
        Assert.True(Quota.Spent(older, [older, newsReset], [], now));
        var futureReset = Item("other", now + 10 * 60_000, "Holiday Gemini quota reset");
        Assert.False(Quota.Spent(ahead, [ahead, futureReset], [], now));
        Assert.Equal(ahead.ExpectedAt, Quota.PendingReset([ahead, futureReset], [], now));
        Assert.False(Quota.Spent(older, [older, futureReset], [], now));
    }

    [Fact]
    public void An_announced_reset_arrives_when_its_weekly_window_starts_early()
    {
        const double hour = 3_600_000, week = 7 * 24 * hour;
        var announced = new FeedItem("codex", false, "ChatGPT reset announced", null, 1798499028_000d, null, "announced", 1798502400_000d);
        const double now = 1798501000_000d;
        // Live case: weekly window runs to 1799105531 (started at 1798500731, 28 min before expectedAt).
        QuotaWindow[] earlyWindow = [new("codex:10080", 10080, 1, 1799105531_000d)];
        Assert.True(Quota.Spent(announced, [announced], earlyWindow, now));
        Assert.Null(Quota.PendingReset([announced], earlyWindow, now));

        // Window started before the announcement: still pending.
        QuotaWindow[] beforeAnnouncement = [new("codex:10080", 10080, 40, (1798499028_000d - 60_000) + week)];
        Assert.False(Quota.Spent(announced, [announced], beforeAnnouncement, now));
        Assert.Equal(announced.ExpectedAt, Quota.PendingReset([announced], beforeAnnouncement, now));

        // Ordinary rollover after publication but more than 2 hours before expectedAt: still pending.
        var farExpected = announced with { ExpectedAt = announced.PublishedAt + 6 * hour };
        QuotaWindow[] earlyRollover = [new("codex:10080", 10080, 1, (announced.PublishedAt + hour) + week)];
        Assert.False(Quota.Spent(farExpected, [farExpected], earlyRollover, now));
        Assert.Equal(farExpected.ExpectedAt, Quota.PendingReset([farExpected], earlyRollover, now));

        // No weekly window: still pending.
        Assert.False(Quota.Spent(announced, [announced], [], now));
        Assert.Equal(announced.ExpectedAt, Quota.PendingReset([announced], [], now));

        // Inferred window start in the future (published 22:00, expected 00:00, now 23:30, start 00:00): still pending (#904).
        const double expectedMidnight = 1798502400_000d;
        var pub22 = expectedMidnight - 2 * hour;
        var at2330 = expectedMidnight - 0.5 * hour;
        var announcedMidnight = announced with { PublishedAt = pub22, ExpectedAt = expectedMidnight };
        QuotaWindow[] futureStartWindow = [new("codex:10080", 10080, 0, expectedMidnight + week)];
        Assert.False(Quota.Spent(announcedMidnight, [announcedMidnight], futureStartWindow, at2330));
        Assert.Equal(expectedMidnight, Quota.PendingReset([announcedMidnight], futureStartWindow, at2330));
    }

    [Fact]
    public void Each_kind_has_its_own_mark()
    {
        // Segoe Fluent's Megaphone, Refresh, Edit and Info.
        Assert.Equal(["\uE789", "\uE72C", "\uE70F", "\uE946"], new[] { "announced", "reset", "changed", null }.Select(Quota.FeedGlyph));
        Assert.Equal(Quota.FeedGlyph(null), Quota.FeedGlyph("other"));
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
