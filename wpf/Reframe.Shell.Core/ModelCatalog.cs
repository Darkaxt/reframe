using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>The models the subscriptions offer, as last found: agy's ids (<c>agy models</c>) and the proxy's (its
/// /v1/models). Empty lists are not known (never fetched, or that source failed every time).</summary>
public sealed record ModelCatalogData(IReadOnlyList<string> Gemini, IReadOnlyList<string> OpenAi, DateTimeOffset CheckedAt);

/// <summary><c>ProfileDir\models.json</c>: which models exist, so pickers offer only those and open_thread refuses a
/// model agy would silently replace with its default (gemini-4-argon). reframe-host's threads.rs reads the same file
/// for open_thread's description.</summary>
public static class ModelCatalog
{
    public const string FileName = "models.json";
    static readonly string[] Levels = ["low", "medium", "high", "xhigh"];

    /// <summary>The catalog the shell loaded or refreshed last; null until then (the static lists apply).</summary>
    public static volatile ModelCatalogData? Current;

    /// <summary><c>agy models</c>' output: a "Fetching available models..." line, then <c>id&lt;TAB&gt;label</c> lines.</summary>
    public static List<string> ParseAgy(string output) =>
        output.Split('\n').Select(l => l.Split('\t')[0].Trim())
            .Where(id => id.Length > 0 && !id.Contains(' ') && id.Contains('-')).Distinct().ToList();

    /// <summary>The ids of an OpenAI-style /v1/models answer (<c>{"data":[{"id":…}]}</c>); none when it is not one.</summary>
    public static List<string> ParseOpenAi(string json)
    {
        try
        {
            if (JsonNode.Parse(json) is not JsonObject { } root || root["data"] is not JsonArray data) return [];
            return data.Select(m => m is JsonObject o && o["id"] is JsonValue v && v.TryGetValue<string>(out var id) ? id.Trim() : null)
                .OfType<string>().Where(id => id.Length > 0).Distinct().ToList();
        }
        catch (JsonException)
        {
            return [];
        }
    }

    /// <summary>A Gemini id without the effort agy's ids carry (gemini-4-neon-xhigh is gemini-4-neon).</summary>
    public static string Family(string id)
    {
        if (!id.StartsWith("gemini-", StringComparison.OrdinalIgnoreCase)) return id;
        foreach (var level in Levels)
            if (id.EndsWith("-" + level, StringComparison.OrdinalIgnoreCase)) return id[..^(level.Length + 1)];
        return id;
    }

    /// <summary>Reframe's Gemini models: the families of agy's gemini ids, in agy's order. Orchestrators and the Claude
    /// models agy also offers are not Gemini threads' models.</summary>
    public static List<string> GeminiFamilies(IEnumerable<string> ids) =>
        ids.Where(id => id.StartsWith("gemini-", StringComparison.OrdinalIgnoreCase) && !id.Contains("orchestrator", StringComparison.OrdinalIgnoreCase))
            .Select(Family).Distinct().ToList();

    /// <summary>What the OpenAI picker offers of the proxy's ids: the GPT models (it lists embedding and other ids too).</summary>
    public static List<string> OpenAiModels(IEnumerable<string> ids) =>
        ids.Where(id => id.StartsWith("gpt-", StringComparison.OrdinalIgnoreCase)).ToList();

    /// <summary>agy's id for <paramref name="wanted"/> (a family with its effort) when agy offers it, else the family's highest
    /// it offers (Carbon has no xhigh); <paramref name="wanted"/> when the catalog does not know the family.</summary>
    public static string AgyId(IReadOnlyList<string> geminiIds, string family, string wanted)
    {
        if (geminiIds.Contains(wanted)) return wanted;
        return Enumerable.Reverse(Levels).Select(l => family + "-" + l).FirstOrDefault(id => geminiIds.Contains(id)) ?? wanted;
    }

    /// <summary>Why open_thread must not open <paramref name="model"/> on <paramref name="provider"/> ("gemini" or "chatgpt"),
    /// with the models there are; null when it may (an unknown catalog allows anything, as before).</summary>
    public static string? Refusal(ModelCatalogData? catalog, string provider, string? model)
    {
        var asked = model?.Trim();
        if (catalog is null || string.IsNullOrEmpty(asked) || asked == "default") return null;
        if (provider == "gemini" && catalog.Gemini.Count > 0)
        {
            var families = GeminiFamilies(catalog.Gemini);
            return families.Contains(Family(asked)) ? null
                : $"{asked} is not available. Available Gemini models: {string.Join(", ", families)}.";
        }
        if (provider == "chatgpt" && catalog.OpenAi.Count > 0)
        {
            // The proxy runs any model it lists as -fast; the other variants only where it lists them.
            return catalog.OpenAi.Contains(asked) || ModelNames.Variant(asked) is { Speed: "fast" } v
                && ModelNames.VariantId(catalog.OpenAi, v.Main, v.Daybreak, "") is not null ? null
                : $"{asked} is not available. Available OpenAI models: {string.Join(", ", OpenAiModels(catalog.OpenAi))}.";
        }
        return null;
    }

    /// <summary>The newest GPT model of each tier the proxy offers, as Claude Code's tier aliases for a ChatGPT thread
    /// (opus = Sol, sonnet = Terra, haiku = Luna): the plain ids <c>gpt-&lt;version&gt;-&lt;tier&gt;</c>, without the
    /// -fast or -daybreak variants. A tier the proxy does not offer is left out.</summary>
    public static Dictionary<string, string> TierModels(IEnumerable<string> openAi)
    {
        var tiers = new Dictionary<string, string>();
        foreach (var (alias, family) in new[] { ("opus", "sol"), ("sonnet", "terra"), ("haiku", "luna") })
        {
            var newest = openAi
                .Select(id => (id, parts: id.Split('-')))
                .Where(m => m.parts.Length == 3 && m.parts[0] == "gpt" && m.parts[2] == family && Version.TryParse(m.parts[1].Contains('.') ? m.parts[1] : m.parts[1] + ".0", out _))
                .OrderByDescending(m => Version.Parse(m.parts[1].Contains('.') ? m.parts[1] : m.parts[1] + ".0"))
                .Select(m => m.id).FirstOrDefault();
            if (newest is not null) tiers[alias] = newest;
        }
        return tiers;
    }

    /// <summary>The catalog <paramref name="file"/> holds, or null (missing, unreadable or not one).</summary>
    public static ModelCatalogData? Load(string file)
    {
        try
        {
            if (JsonNode.Parse(File.ReadAllText(file)) is not JsonObject root) return null;
            List<string> Ids(string key) => root[key] is JsonArray a
                ? a.Select(n => n is JsonValue v && v.TryGetValue<string>(out var s) ? s : null).OfType<string>().ToList() : [];
            var at = root["checkedAt"] is JsonValue c && c.TryGetValue<string>(out var text) && DateTimeOffset.TryParse(text, out var t) ? t : DateTimeOffset.MinValue;
            return new(Ids("gemini"), Ids("openai"), at);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    public static void Save(string file, ModelCatalogData catalog)
    {
        var json = new JsonObject
        {
            ["gemini"] = new JsonArray(catalog.Gemini.Select(id => (JsonNode?)id).ToArray()),
            ["openai"] = new JsonArray(catalog.OpenAi.Select(id => (JsonNode?)id).ToArray()),
            ["checkedAt"] = catalog.CheckedAt.ToString("o"),
        };
        // Written whole then moved: threads.rs may read it at any time.
        var temp = file + ".tmp";
        File.WriteAllText(temp, json.ToJsonString(new JsonSerializerOptions { WriteIndented = true }));
        File.Move(temp, file, overwrite: true);
    }

    /// <summary>agy as spawn_plan's find_agy finds it: REFRAME_AGY_BIN (when there), else agy.exe on PATH, else winget's Links.</summary>
    public static string? FindAgy(Func<string, string?> env, Func<string, bool> exists)
    {
        if (env("REFRAME_AGY_BIN") is { Length: > 0 } over) return exists(over) ? over : null;
        var dirs = (env("PATH") ?? "").Split(';', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries)
            .Select(d => Path.Combine(d, "agy.exe"));
        if (env("LOCALAPPDATA") is { Length: > 0 } local) dirs = dirs.Append(Path.Combine(local, "Microsoft", "WinGet", "Links", "agy.exe"));
        return dirs.FirstOrDefault(exists);
    }
}
