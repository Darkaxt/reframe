using System.Globalization;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class CommitShareTests
{
    [Fact]
    public void Parse_handles_valid_entries_missing_fields_and_null()
    {
        Assert.Empty(CommitShare.Parse(null));

        var raw = JsonNode.Parse("""
            {
              "managers": [
                { "id": "m1", "own": { "product": 74, "tests": 32 }, "others": { "product": 8077, "tests": 3415 } },
                { "id": "m2", "own": { "product": 1 } },
                { "own": { "product": 5 } }
              ]
            }
            """);
        var shares = CommitShare.Parse(raw);
        Assert.Equal(2, shares.Count);
        Assert.Equal(new CommitLines(74, 32), shares["m1"].Own);
        Assert.Equal(new CommitLines(8077, 3415), shares["m1"].Others);
        Assert.Equal(new CommitLines(1, 0), shares["m2"].Own);
        Assert.Equal(new CommitLines(0, 0), shares["m2"].Others);
    }

    [Fact]
    public void Line_formats_plural_singular_zeros_and_thousands_independent_of_culture()
    {
        var previous = CultureInfo.CurrentCulture;
        try
        {
            CultureInfo.CurrentCulture = CultureInfo.GetCultureInfo("de-DE");
            var plural = new ManagerCommitShare("m1", new(74, 32), new(8077, 3415));
            Assert.Equal(
                "Committed itself in 7 days: 74 lines of code, 32 of tests; its workers: 8,077 and 3,415",
                CommitShare.Line(plural));

            var singular = new ManagerCommitShare("m2", new(1, 1), new(1000, 1));
            Assert.Equal(
                "Committed itself in 7 days: 1 line of code, 1 of tests; its workers: 1,000 and 1",
                CommitShare.Line(singular));

            var zeros = new ManagerCommitShare("m3", new(0, 0), new(0, 0));
            Assert.Equal("", CommitShare.Line(zeros));
            Assert.Equal("", CommitShare.Line(null));
        }
        finally
        {
            CultureInfo.CurrentCulture = previous;
        }
    }

    [Fact]
    public void SidebarView_adds_sentence_for_live_and_ended_managers_and_skips_missing()
    {
        var live = new ListItem
        {
            Kind = ListItemKind.App, Id = "s-live", ClaudeSessionId = "c-live", Label = "Manager live",
            Cwd = @"C:\work\proj", Status = "idle", WindowId = "w1", WindowNumber = 1,
            LastActiveAt = 1_700_000_000_000, Provider = "claude",
        };
        var ended = new ListItem
        {
            Kind = ListItemKind.App, Id = "s-ended", ClaudeSessionId = "c-ended", Label = "Manager ended",
            Cwd = @"C:\work\proj", Status = "ended", LastActiveAt = 1_700_000_000_000, Provider = "claude",
        };
        var plain = new ListItem
        {
            Kind = ListItemKind.App, Id = "s-plain", ClaudeSessionId = "c-plain", Label = "Worker",
            Cwd = @"C:\work\proj", Status = "idle", WindowId = "w1", WindowNumber = 1,
            LastActiveAt = 1_700_000_000_000, Provider = "claude",
        };

        var list = new SessionList { App = [live, ended, plain] };
        var shares = new Dictionary<string, ManagerCommitShare>
        {
            ["s-live"] = new("s-live", new(74, 32), new(8077, 3415)),
            ["s-ended"] = new("s-ended", new(1, 0), new(50, 10)),
        };

        var sections = SidebarView.Build(list, 1_700_000_060_000, commitShares: shares);
        var byId = sections.Recents.ToDictionary(r => r.Ref.SessionId!);

        Assert.Contains("Committed itself in 7 days: 74 lines of code, 32 of tests; its workers: 8,077 and 3,415", byId["s-live"].Tooltip);
        Assert.Contains("Committed itself in 7 days: 1 line of code, 0 of tests; its workers: 50 and 10", byId["s-ended"].Tooltip);
        Assert.DoesNotContain("Committed itself", byId["s-plain"].Tooltip);
    }

    [Fact]
    public async Task Cache_skips_hidden_window_throttles_to_hourly_and_handles_unknown_method()
    {
        var cache = new CommitShareCache();
        var calls = 0;
        var t0 = new DateTimeOffset(2026, 12, 29, 2, 0, 0, TimeSpan.Zero);
        Task<JsonNode?> Fetch()
        {
            calls++;
            return Task.FromResult<JsonNode?>(JsonNode.Parse("""{ "managers": [{ "id": "m1", "own": { "product": 10, "tests": 2 }, "others": { "product": 100, "tests": 20 } }] }"""));
        }

        // Not asked while no window shows.
        Assert.False(await cache.RefreshIfDueAsync(Fetch, windowVisible: false, t0));
        Assert.Equal(0, calls);

        // Asked once when visible.
        Assert.True(await cache.RefreshIfDueAsync(Fetch, windowVisible: true, t0));
        Assert.Equal(1, calls);
        Assert.True(cache.Shares.ContainsKey("m1"));

        // Not asked twice within the hour.
        Assert.False(await cache.RefreshIfDueAsync(Fetch, windowVisible: true, t0.AddMinutes(59)));
        Assert.Equal(1, calls);

        // Asked again after the hour.
        Assert.True(await cache.RefreshIfDueAsync(Fetch, windowVisible: true, t0.AddHours(1)));
        Assert.Equal(2, calls);

        // Older host answering unknown-method: no error, not asked within the hour, retried after it when a newer host answers.
        var oldCache = new CommitShareCache();
        var oldCalls = 0;
        Task<JsonNode?> OldThenNewFetch()
        {
            oldCalls++;
            if (oldCalls == 1) throw new HostServiceException("unknown-method", "unknown method: commits.share");
            return Task.FromResult<JsonNode?>(JsonNode.Parse("""{ "managers": [{ "id": "m1", "own": { "product": 5, "tests": 1 }, "others": { "product": 20, "tests": 4 } }] }"""));
        }
        Assert.False(await oldCache.RefreshIfDueAsync(OldThenNewFetch, windowVisible: true, t0));
        Assert.Empty(oldCache.Shares);
        Assert.False(await oldCache.RefreshIfDueAsync(OldThenNewFetch, windowVisible: true, t0.AddMinutes(59)));
        Assert.Equal(1, oldCalls);
        Assert.True(await oldCache.RefreshIfDueAsync(OldThenNewFetch, windowVisible: true, t0.AddHours(1)));
        Assert.Equal(2, oldCalls);
        Assert.True(oldCache.Shares.ContainsKey("m1"));
    }
}
