using System.Globalization;

namespace Reframe.Shell.Core;

/// <summary>Models by their commercial names: "opus" is Claude Opus, "gpt-6.1-sol-fast" is GPT-6.1 Sol Fast. What /model is
/// typed with stays the id.</summary>
public static class ModelNames
{
    public static readonly IReadOnlyList<string> Claude = ["default", "fable", "opus", "sonnet", "haiku"];
    /// <summary>Gemini's models (Google's Antigravity CLI, agy), by family: the thread's effort picks agy's variant
    /// (gemini-4-neon with effort high runs gemini-4-neon-high; spawn_plan's agy_model, AgyModel here).</summary>
    public static IReadOnlyList<string> Gemini =>
        ModelCatalog.Current is { Gemini.Count: > 0 } c && ModelCatalog.GeminiFamilies(c.Gemini) is { Count: > 0 } found ? found : StaticGemini;
    /// <summary>The Gemini families before agy was asked (ModelCatalog), or when it could not be.</summary>
    public static readonly IReadOnlyList<string> StaticGemini = ["gemini-4-neon", "gemini-4-carbon", "gemini-4-hydrogen"];
    static readonly string[] AgyLevels = ["low", "medium", "high", "xhigh"];

    /// <summary>A Gemini model without the effort agy's id carries (gemini-4-neon-xhigh is gemini-4-neon).</summary>
    public static string GeminiFamily(string id) =>
        Gemini.Concat(StaticGemini).FirstOrDefault(f => AgyLevels.Any(l => id.Equals(f + "-" + l, StringComparison.OrdinalIgnoreCase))) ?? id;

    /// <summary>agy's id for a Gemini family and an effort (as spawn_plan's agy_model): Neon and Hydrogen go up to xhigh,
    /// the others to high; no effort is high. A variant agy does not offer (ModelCatalog) is the family's highest it does.
    /// Any other id is returned as it is.</summary>
    public static string AgyModel(string model, string? effort)
    {
        if (!Gemini.Contains(model)) return model;
        var top = model is "gemini-4-neon" or "gemini-4-hydrogen" ? "xhigh" : "high";
        var wanted = model + "-" + (effort switch { "low" => "low", "medium" => "medium", "xhigh" or "max" => top, _ => "high" });
        return ModelCatalog.Current is { Gemini.Count: > 0 } c ? ModelCatalog.AgyId(c.Gemini, model, wanted) : wanted;
    }

    /// <summary>The OpenAI models: the proxy's GPT models (ModelCatalog), each with the -fast variant the static list has
    /// for it; before the proxy was asked, or when it could not be, the static list.</summary>
    public static IReadOnlyList<string> OpenAi =>
        ModelCatalog.Current is { OpenAi.Count: > 0 } c && ModelCatalog.OpenAiModels(c.OpenAi) is { Count: > 0 } found
            ? ["default", .. found.SelectMany(id => StaticOpenAi.Contains(id + "-fast") && !found.Contains(id + "-fast") ? new[] { id, id + "-fast" } : new[] { id })]
            : StaticOpenAi;
    public static readonly IReadOnlyList<string> StaticOpenAi = ["default", "gpt-6.2-sol", "gpt-6.2-sol-fast", "gpt-6.2-astra", "gpt-6.2-astra-fast", "gpt-6.1-sol", "gpt-6.1-sol-fast", "gpt-6.1-terra", "gpt-6.1-terra-fast"];

    /// <summary>The proxy's variants, as MODEL_VARIANTS in spawn_plan/providers.rs has them.</summary>
    public static readonly string[] VariantWords = ["ultrafast", "fast", "daybreak"];

    /// <summary>An OpenAI id split into its main model and the variant words it ends with: gpt-6-sol-daybreak is gpt-6-sol with
    /// Daybreak, gpt-6.1-sol-ultrafast gpt-6.1-sol at Ultrafast speed. Any other id is its own main model.</summary>
    public static (string Main, bool Daybreak, string Speed) Variant(string id)
    {
        var (main, words) = Split(id);
        return (main, words.Contains("daybreak"), words.Find(w => w != "daybreak") ?? "");
    }

    /// <summary>An OpenAI id's main model and every variant word it ends with, the last first.</summary>
    static (string Main, List<string> Words) Split(string id)
    {
        var (main, words) = (id.Trim(), new List<string>());
        if (main.StartsWith("gpt-", StringComparison.OrdinalIgnoreCase))
            while (VariantWords.FirstOrDefault(w => main.EndsWith("-" + w, StringComparison.OrdinalIgnoreCase) && main.Length > w.Length + 5) is { } word)
            {
                words.Add(word);
                main = main[..^(word.Length + 1)];
            }
        return (main, words);
    }

    /// <summary>Whether the proxy runs an id, by those it lists (spawn_plan/providers.rs proxy_runs): any of them as -fast too, once;
    /// the other variants only where listed.</summary>
    public static bool ProxyRuns(IReadOnlyList<string> listed, string id)
    {
        // To the letter and for any id, as the proxy takes them; what a name shows is Split's.
        static (string Main, List<string> Words) Exact(string id)
        {
            var words = new List<string>();
            while (VariantWords.FirstOrDefault(w => id.EndsWith("-" + w, StringComparison.Ordinal)) is { } word)
            {
                words.Add(word);
                id = id[..^(word.Length + 1)];
            }
            return (id, words);
        }
        if (listed.Contains(id)) return true;
        var (main, words) = Exact(id);
        return words.Remove("fast") && listed.Any(l => Exact(l) is var known && known.Main == main && known.Words.SequenceEqual(words));
    }

    /// <summary>The id among <paramref name="ids"/> of a main model with these variants (the words in either order), or null
    /// when the model is not offered so.</summary>
    public static string? VariantId(IEnumerable<string> ids, string main, bool daybreak, string speed) =>
        ids.FirstOrDefault(id => Variant(id) is var v && string.Equals(v.Main, main, StringComparison.OrdinalIgnoreCase)
            && v.Daybreak == daybreak && v.Speed == speed);

    /// <summary>The OpenAI main models (the variants left to the Fast, Ultrafast and Daybreak toggles), in the list's order.</summary>
    public static IReadOnlyList<string> OpenAiMain => [.. OpenAi.Select(id => Variant(id).Main).Distinct(StringComparer.OrdinalIgnoreCase)];

    /// <summary>The models the chat view offers for a provider ("anthropic", "chatgpt" or "gemini").</summary>
    public static IReadOnlyList<string> Choices(string? provider) => provider switch { "anthropic" => Claude, "gemini" => Gemini, _ => OpenAi };

    /// <summary>What a model select offers for a provider: "" (the provider's default) first, then its models. A model set
    /// before that is not one of them (typed by hand, or retired) is listed last, not Known, so it shows as it is until
    /// another is picked. Selected is the entry for <paramref name="current"/> (a Gemini id with its effort is its family).</summary>
    public static (IReadOnlyList<(string Value, string Label, bool Known)> Options, string Selected) Options(string? provider, string? current)
    {
        var model = current?.Trim() is { Length: > 0 } m && m != "default" ? m : "";
        if (provider == "gemini" && model.Length > 0) model = GeminiFamily(model);
        // OpenAI: the main models only; a variant the list has is picked as its main model (its toggles say the rest).
        var openAi = provider is not ("anthropic" or "gemini");
        if (openAi && model.Length > 0 && OpenAi.Contains(model, StringComparer.OrdinalIgnoreCase)) model = Variant(model).Main;
        var options = new List<(string, string, bool)> { ("", "Default", true) };
        options.AddRange((openAi ? OpenAiMain : Choices(provider)).Where(id => id != "default").Select(id => (id, Label(id), true)));
        if (model.Length > 0 && !options.Any(o => o.Item1 == model)) options.Add((model, Label(model), false));
        return (options, model);
    }

    public static string Label(string? id)
    {
        if (string.IsNullOrWhiteSpace(id) || id == "default") return "Default";
        var text = id.Trim();
        var bracket = text.IndexOf('[');
        var suffix = bracket > 0 ? " " + text[bracket..] : "";
        if (bracket > 0) text = text[..bracket];
        var parts = text.Split('-', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length == 0) return id;
        string name;
        if (parts[0].Equals("gpt", StringComparison.OrdinalIgnoreCase) && parts.Length > 1)
            name = "GPT-" + parts[1] + (parts.Length > 2 ? " " + string.Join(' ', parts.Skip(2).Select(Word)) : "");
        else if (parts[0].Equals("claude", StringComparison.OrdinalIgnoreCase) || parts[0] is "fable" or "opus" or "sonnet" or "haiku")
        {
            var words = parts[0].Equals("claude", StringComparison.OrdinalIgnoreCase) ? parts.Skip(1).ToArray() : parts;
            var family = words.TakeWhile(w => !char.IsDigit(w[0])).Select(Word);
            var version = string.Join('.', words.SkipWhile(w => !char.IsDigit(w[0])).TakeWhile(w => w.Length <= 2 && w.All(char.IsDigit)));
            name = "Claude " + string.Join(' ', family) + (version.Length > 0 ? " " + version : "");
        }
        else name = string.Join(' ', parts.Select(Word));
        return name + suffix;
    }

    static string Word(string w) => w.Length == 0 ? w : char.ToUpper(w[0], CultureInfo.InvariantCulture) + w[1..];
}
