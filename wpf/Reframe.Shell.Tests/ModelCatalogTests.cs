using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Which models the subscriptions offer (models.json): agy's and the proxy's lists, and open_thread's check.
/// Nothing here sets ModelCatalog.Current, which the other tests' static lists depend on.</summary>
public class ModelCatalogTests
{
    static readonly string[] AgyIds =
    [
        "gemini-4-neon-high", "gemini-4-neon-xhigh", "gemini-4-neon-medium", "gemini-4-neon-low",
        "gemini-4-carbon-medium", "gemini-4-carbon-high", "gemini-4-carbon-low",
        "gemini-4-hydrogen-high", "gemini-4-hydrogen-xhigh",
        "gemini-pro-orchestrator", "gemini-pro-orchestrator-neon", "claude-opus-5-5-high",
    ];

    [Fact]
    public void Agy_models_output_gives_its_ids()
    {
        var output = "Fetching available models...\r\n\r\ngemini-4-neon-high\tGemini 4 Neon (High)\r\n\n" +
            "gemini-4-carbon-low\tGemini 4 Carbon (Low)\nclaude-opus-5-5-high\tClaude Opus 5.5 (High)\n  \n";
        Assert.Equal(["gemini-4-neon-high", "gemini-4-carbon-low", "claude-opus-5-5-high"], ModelCatalog.ParseAgy(output));
        Assert.Empty(ModelCatalog.ParseAgy("Fetching available models...\n"));
    }

    [Fact]
    public void The_proxys_models_are_its_ids()
    {
        Assert.Equal(["gpt-6.1-sol", "gpt-5.5"],
            ModelCatalog.ParseOpenAi("""{"object":"list","data":[{"id":"gpt-6.1-sol","object":"model"},{"id":"gpt-5.5"},{"object":"model"}]}"""));
        Assert.Empty(ModelCatalog.ParseOpenAi("<html>"));
        Assert.Empty(ModelCatalog.ParseOpenAi("""{"error":"down"}"""));
        Assert.Equal(["gpt-6.1-sol"], ModelCatalog.OpenAiModels(["gpt-6.1-sol", "text-embedding-3"]));
    }

    [Fact]
    public void Gemini_models_are_the_families_without_orchestrators_or_claude()
    {
        Assert.Equal(["gemini-4-neon", "gemini-4-carbon", "gemini-4-hydrogen"], ModelCatalog.GeminiFamilies(AgyIds));
        Assert.Equal("gemini-4-neon", ModelCatalog.Family("gemini-4-neon-xhigh"));
        Assert.Equal("claude-opus-5-5-high", ModelCatalog.Family("claude-opus-5-5-high"));
    }

    [Fact]
    public void An_effort_agy_does_not_offer_is_the_familys_highest()
    {
        Assert.Equal("gemini-4-carbon-high", ModelCatalog.AgyId(AgyIds, "gemini-4-carbon", "gemini-4-carbon-xhigh"));
        Assert.Equal("gemini-4-hydrogen-xhigh", ModelCatalog.AgyId(AgyIds, "gemini-4-hydrogen", "gemini-4-hydrogen-low"));
        Assert.Equal("gemini-4-neon-low", ModelCatalog.AgyId(AgyIds, "gemini-4-neon", "gemini-4-neon-low"));
        Assert.Equal("gemini-5-x-high", ModelCatalog.AgyId(AgyIds, "gemini-5-x", "gemini-5-x-high"));
    }

    [Fact]
    public void Open_thread_refuses_a_model_the_catalog_does_not_have()
    {
        var catalog = new ModelCatalogData(AgyIds, ["gpt-6.1-sol", "gpt-6.1-terra", "text-embedding-3"], DateTimeOffset.UnixEpoch);
        // Never fetched, or nothing from that source: allowed as before.
        Assert.Null(ModelCatalog.Refusal(null, "gemini", "gemini-4-argon"));
        Assert.Null(ModelCatalog.Refusal(catalog with { Gemini = [] }, "gemini", "gemini-4-argon"));
        Assert.Null(ModelCatalog.Refusal(catalog, "gemini", null));
        Assert.Null(ModelCatalog.Refusal(catalog, "gemini", "gemini-4-carbon"));
        Assert.Null(ModelCatalog.Refusal(catalog, "gemini", "gemini-4-neon-xhigh"));
        Assert.Null(ModelCatalog.Refusal(catalog, "chatgpt", "gpt-6.1-sol-fast"));
        var daybreak = catalog with { OpenAi = ["gpt-6.1-sol", "gpt-6.1-sol-daybreak", "gpt-6.2-sol"] };
        Assert.Null(ModelCatalog.Refusal(daybreak, "chatgpt", "gpt-6.1-sol-daybreak-fast"));
        Assert.NotNull(ModelCatalog.Refusal(daybreak, "chatgpt", "gpt-6.2-sol-daybreak"));
        Assert.NotNull(ModelCatalog.Refusal(daybreak, "chatgpt", "gpt-6.2-sol-ultrafast"));
        Assert.Null(ModelCatalog.Refusal(catalog, "chatgpt", "text-embedding-3"));
        string[] listed = ["gpt-6.1-sol", "gpt-6.1-sol-daybreak", "gpt-6.2-sol"];
        foreach (var id in new[] { "gpt-6.1-sol-daybreak", "gpt-6.1-sol-daybreak-fast", "gpt-6.1-sol-fast-daybreak", "gpt-6.2-sol-fast" }) Assert.True(ModelNames.ProxyRuns(listed, id), id);
        foreach (var id in new[] { "gpt-6.2-sol-daybreak", "gpt-6.1-sol-ultrafast", "gpt-6.1-sol-fast-fast", "gpt-6.1-sol-ultrafast-fast" }) Assert.False(ModelNames.ProxyRuns(listed, id), id);
        // As the host tells it (threads/tests.rs): any listed id, and to the letter.
        Assert.True(ModelNames.ProxyRuns(["o3", "gpt-6.2-sol"], "o3-fast"));
        Assert.False(ModelNames.ProxyRuns(["o3", "gpt-6.2-sol"], "gpt-6.2-sol-FAST"));
        Assert.Null(ModelCatalog.Refusal(catalog, "anthropic", "opus"));
        Assert.Equal("gemini-3.8-flash is not available. Available Gemini models: gemini-4-neon, gemini-4-carbon, gemini-4-hydrogen.",
            ModelCatalog.Refusal(catalog, "gemini", "gemini-3.8-flash"));
        Assert.Equal("gpt-9 is not available. Available OpenAI models: gpt-6.1-sol, gpt-6.1-terra.",
            ModelCatalog.Refusal(catalog, "chatgpt", "gpt-9"));
    }

    [Fact]
    public void The_catalog_is_kept_in_models_json()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-shell-tests", Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        try
        {
            var file = Path.Combine(dir, ModelCatalog.FileName);
            Assert.Null(ModelCatalog.Load(file));
            var at = new DateTimeOffset(2026, 12, 5, 10, 0, 0, TimeSpan.Zero);
            ModelCatalog.Save(file, new ModelCatalogData(["gemini-4-neon-high"], ["gpt-6.1-sol"], at));
            var loaded = ModelCatalog.Load(file)!;
            Assert.Equal(new[] { "gemini-4-neon-high" }, loaded.Gemini);
            Assert.Equal(new[] { "gpt-6.1-sol" }, loaded.OpenAi);
            Assert.Equal(at, loaded.CheckedAt);
            File.WriteAllText(file, "{ broken");
            Assert.Null(ModelCatalog.Load(file));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void The_tier_aliases_are_the_newest_plain_model_of_each_tier()
    {
        var ids = new[] { "gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-luna", "gpt-6-luna-fast", "gpt-6-sol", "gpt-6-sol-daybreak",
            "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.2-sol-fast", "opencode-go/gpt-6-luna", "claude-opus-5" };
        var tiers = ModelCatalog.TierModels(ids);
        Assert.Equal("gpt-6.2-sol", tiers["opus"]);
        Assert.Equal("gpt-6.1-terra", tiers["sonnet"]);
        Assert.Equal("gpt-6-luna", tiers["haiku"]);
        Assert.Empty(ModelCatalog.TierModels(["gpt-5.4", "claude-opus-5"]));
    }

    [Fact]
    public void Agy_is_found_as_spawn_plan_finds_it()
    {
        var there = new HashSet<string> { @"C:\bin\agy.exe", @"C:\L\Microsoft\WinGet\Links\agy.exe" };
        string? Env(Dictionary<string, string> values, string key) => values.GetValueOrDefault(key);
        Assert.Equal(@"C:\bin\agy.exe", ModelCatalog.FindAgy(k => Env(new() { ["PATH"] = @"C:\x;C:\bin", ["LOCALAPPDATA"] = @"C:\L" }, k), there.Contains));
        Assert.Equal(@"C:\L\Microsoft\WinGet\Links\agy.exe", ModelCatalog.FindAgy(k => Env(new() { ["PATH"] = @"C:\x", ["LOCALAPPDATA"] = @"C:\L" }, k), there.Contains));
        Assert.Null(ModelCatalog.FindAgy(k => Env(new() { ["REFRAME_AGY_BIN"] = @"D:\missing.exe", ["PATH"] = @"C:\bin" }, k), there.Contains));
    }
}
