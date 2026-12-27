using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ThreadModelChangeTests
{
    static readonly ModelCatalogData Catalog = new(
        ["gemini-4-neon-low", "gemini-4-neon-medium", "gemini-4-neon-high", "gemini-4-neon-xhigh", "gemini-4-carbon-high"],
        ["gpt-6.2-sol", "gpt-6.3-astra"], DateTimeOffset.Now);

    static (string?, string?, string?) Ok(string? model, string? effort) => (model, effort, null);

    [Fact]
    public void An_effort_alone_is_taken_for_any_provider()
    {
        Assert.Equal(Ok(null, "medium"), ThreadModelChange.Check("gemini", null, "medium", Catalog));
        Assert.Equal(Ok(null, "high"), ThreadModelChange.Check("chatgpt", "", "high", Catalog));
        Assert.Equal(Ok(null, "xhigh"), ThreadModelChange.Check("anthropic", null, "xhigh", Catalog));
    }

    [Fact]
    public void Refuses_nothing_to_change_an_unknown_effort_and_unavailable_models()
    {
        Assert.NotNull(ThreadModelChange.Check("chatgpt", null, null, Catalog).Refusal);
        Assert.NotNull(ThreadModelChange.Check("chatgpt", null, "turbo", Catalog).Refusal);
        Assert.Contains("gpt-6.3-astra", ThreadModelChange.Check(null, "gpt-5", null, Catalog).Refusal);
        Assert.Contains("gemini-4-neon", ThreadModelChange.Check("gemini", "gemini-4-argon", null, Catalog).Refusal);
        Assert.NotNull(ThreadModelChange.Check("anthropic", "gpt-6.2-sol", null, Catalog).Refusal);
    }

    [Fact]
    public void Models_are_stored_as_the_record_keeps_them()
    {
        Assert.Equal(Ok("gpt-6.3-astra", null), ThreadModelChange.Check(null, " gpt-6.3-astra ", null, Catalog));
        Assert.Equal(Ok("gpt-6.2-sol-fast", "low"), ThreadModelChange.Check("chatgpt", "gpt-6.2-sol-fast", "low", Catalog));
        Assert.Equal(Ok("sonnet", null), ThreadModelChange.Check("anthropic", "sonnet", null, Catalog));
        Assert.Equal(Ok("claude-opus-5-5", "high"), ThreadModelChange.Check("anthropic", "claude-opus-5-5", "high", Catalog));
        // A Gemini thread keeps the family; agy's id with an effort gives that effort unless one is named.
        Assert.Equal(Ok("gemini-4-neon", null), ThreadModelChange.Check("gemini", "gemini-4-neon", null, Catalog));
        Assert.Equal(Ok("gemini-4-neon", "xhigh"), ThreadModelChange.Check("gemini", "gemini-4-neon-xhigh", null, Catalog));
        Assert.Equal(Ok("gemini-4-neon", "medium"), ThreadModelChange.Check("gemini", "gemini-4-neon-xhigh", "medium", Catalog));
    }

    [Fact]
    public void A_turn_still_on_the_old_model_or_effort_does_not_undo_the_change()
    {
        // Asked to move from opus to sonnet: a turn that ended before /model went in still shows opus.
        Assert.True(ThreadModelChange.Stale("claude-opus-5-5", "sonnet", "claude-opus-5-5"));
        Assert.False(ThreadModelChange.Stale("claude-opus-5-5", "sonnet", "claude-sonnet-5"));
        // Something else again: the user typed a /model of their own, which counts.
        Assert.False(ThreadModelChange.Stale("claude-opus-5-5", "sonnet", "claude-haiku-5"));
        // Nothing known from before, or nothing asked: no reason to hold the sync back.
        Assert.False(ThreadModelChange.Stale(null, "sonnet", "claude-opus-5-5"));
        Assert.False(ThreadModelChange.Stale("claude-opus-5-5", null, "claude-opus-5-5"));
        Assert.True(ThreadModelChange.StaleEffort("high", "medium", "high"));
        Assert.False(ThreadModelChange.StaleEffort("high", "medium", "medium"));
        Assert.False(ThreadModelChange.StaleEffort(null, "medium", "high"));
    }

    [Fact]
    public void A_change_is_watched_until_turns_showed_all_of_it()
    {
        const string opus = "claude-opus-5-5", sonnet = "claude-sonnet-5";
        // The effort was never told before: a turn that still shows the old one tells it, so the next, without one, proves nothing.
        var both = new ThreadModelChange.Evidence("opus", "high", "sonnet", "medium");
        Assert.Equal((true, true, false), both.See(opus, "high", true, false));
        Assert.Equal((false, false, false), both.See(sonnet, null, true, false));
        Assert.Equal((false, false, false), both.See(null, null, true, false));
        Assert.Equal((false, false, true), both.See(null, "medium", true, false));
        // Also when that turn ended before the change went in.
        var effort = new ThreadModelChange.Evidence("opus", "high", null, "medium");
        Assert.Equal((false, true, false), effort.See(opus, "high", false, false));
        Assert.Equal((false, false, false), effort.See(opus, null, true, false));
        Assert.Equal((false, false, true), effort.See(opus, "medium", true, false));
        // A client that never tells its effort.
        Assert.True(new ThreadModelChange.Evidence("opus", null, null, "medium").See(opus, null, true, false).Done);
        Assert.False(new ThreadModelChange.Evidence("opus", null, null, "medium").See(opus, null, true, true).Done);
        // What it ran before was not known: a turn before the change went in shows that.
        var unknown = new ThreadModelChange.Evidence(null, null, "sonnet", "medium");
        Assert.Equal((true, true, false), unknown.See(opus, "high", false, false));
        Assert.Equal((true, true, false), unknown.See(opus, "high", true, false));
        Assert.Equal((false, false, true), unknown.See(sonnet, "medium", true, false));
    }

    [Fact]
    public void An_effort_a_family_does_not_have_is_the_nearest_it_has()
    {
        Assert.Equal("high", ThreadModelChange.GeminiEffort("gemini-4-carbon", "xhigh"));
        Assert.Equal("xhigh", ThreadModelChange.GeminiEffort("gemini-4-neon", "xhigh"));
        Assert.Null(ThreadModelChange.GeminiEffort("gemini-4-neon", null));
    }

    [Fact]
    public void A_change_shows_until_the_client_has_it()
    {
        var (was, now) = (("opus", "medium"), ("sonnet", "high"));
        string Text(ModelInUse? live, bool given, string? failed = null) => ThreadModelChange.Show("anthropic", now, live, was, given, failed).Text;
        Assert.EndsWith(", pending", Text(null, false));
        Assert.EndsWith(", pending", Text(null, true));
        Assert.EndsWith(", the restart failed", Text(null, true, "the restart failed"));
        Assert.DoesNotContain("→", ThreadModelChange.Show("anthropic", now, null, null, false, null).Text);
    }

    [Fact]
    public void Types_model_then_effort()
    {
        Assert.Equal(new[] { "/model gpt-6.3-astra", "/effort high" }, ThreadModelChange.Commands("gpt-6.3-astra", "high"));
        Assert.Equal(new[] { "/effort medium" }, ThreadModelChange.Commands(null, "medium"));
        Assert.Empty(ThreadModelChange.Commands(null, null));
    }
}
