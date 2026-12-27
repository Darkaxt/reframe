using TextMateSharp.Grammars;
using TextMateSharp.Registry;
using TextMateSharp.Themes;

namespace Reframe.Shell.Core;

/// <summary>The colours of code, from VS Code's own grammars (TextMateSharp, github.com/danipen/TextMateSharp, MIT). Nothing is
/// loaded before the first block asks. Work is done off the UI thread, one block at a time.</summary>
public static class CodeColors
{
    /// <summary>A run of one colour ("#RRGGBB"); what lies between runs has the text's own.</summary>
    public readonly record struct Run(int Start, int Length, string Color);

    const int MaxBlocks = 200, MaxCached = 10 * 1024 * 1024, MaxCode = 500_000, MaxLine = 20_000;
    static readonly TimeSpan LineTime = TimeSpan.FromMilliseconds(100), BlockTime = TimeSpan.FromSeconds(3);
    static readonly SemaphoreSlim turn = new(1, 1);
    static readonly object gate = new();
    static readonly Dictionary<(string, string), LinkedListNode<((string, string) Key, IReadOnlyList<Run> Runs, int Size)>> cached = [];
    static readonly LinkedList<((string, string) Key, IReadOnlyList<Run> Runs, int Size)> recent = [];
    static int size;
    static Colorer? colorer;

    /// <summary>Whether the grammars were loaded (nothing asked for colours before).</summary>
    public static bool Loaded => Volatile.Read(ref colorer) is not null;

    /// <summary>The colours when they are known already.</summary>
    public static IReadOnlyList<Run>? Known(string code, string language)
    {
        lock (gate)
        {
            if (!cached.TryGetValue((language, code), out var node)) return null;
            recent.Remove(node);
            recent.AddFirst(node);
            return node.Value.Runs;
        }
    }

    /// <summary>The colours of a block; none for a language without a grammar, or when it cannot be coloured. The language is a
    /// fence's word or a file name.</summary>
    public static async Task<IReadOnlyList<Run>> Of(string code, string language)
    {
        if (language.Length == 0 || code.Length > MaxCode) return [];
        if (Known(code, language) is { } known) return known;
        await turn.WaitAsync().ConfigureAwait(false);
        try
        {
            if (Known(code, language) is { } meanwhile) return meanwhile;
            var runs = await Task.Run(() => (colorer ??= new Colorer()).Color(code, language)).ConfigureAwait(false);
            Keep((language, code), runs);
            return runs;
        }
        catch (Exception e) when (e is not OutOfMemoryException)
        {
            // A grammar that fails on some code leaves it plain.
            System.Diagnostics.Trace.WriteLine($"colours of {language}: {e.Message}");
            Keep((language, code), []);
            return [];
        }
        finally
        {
            turn.Release();
        }
    }

    static void Keep((string, string Code) key, IReadOnlyList<Run> runs)
    {
        lock (gate)
        {
            var bytes = key.Code.Length * 2 + runs.Count * 16;
            if (cached.ContainsKey(key) || bytes > MaxCached) return;
            cached[key] = recent.AddFirst((key, runs, bytes));
            size += bytes;
            while (recent.Count > MaxBlocks || size > MaxCached)
            {
                var last = recent.Last!.Value;
                recent.RemoveLast();
                cached.Remove(last.Key);
                size -= last.Size;
            }
        }
    }

    sealed class Colorer
    {
        readonly RegistryOptions options = new(ThemeName.DarkPlus);
        readonly Registry registry;
        readonly Theme theme;
        readonly Dictionary<string, string> languages = new(StringComparer.OrdinalIgnoreCase);
        readonly Dictionary<string, IGrammar?> grammars = [];
        readonly Dictionary<string, string?> colors = [];

        public Colorer()
        {
            registry = new Registry(options);
            theme = registry.GetTheme();
            foreach (var language in options.GetAvailableLanguages())
            {
                languages.TryAdd(language.Id, language.Id);
                foreach (var alias in language.Aliases ?? []) languages.TryAdd(alias, language.Id);
                foreach (var extension in language.Extensions ?? []) languages.TryAdd(extension.TrimStart('.'), language.Id);
            }
            // Words agents write on a fence that VS Code has no name for.
            foreach (var (word, id) in (ReadOnlySpan<(string, string)>)[("sh", "shellscript"), ("bash", "shellscript"), ("zsh", "shellscript"), ("shell", "shellscript"), ("console", "shellscript"),
                ("pwsh", "powershell"), ("ps1", "powershell"), ("ps", "powershell"), ("cs", "csharp"), ("c#", "csharp"), ("js", "javascript"), ("mjs", "javascript"), ("cjs", "javascript"),
                ("ts", "typescript"), ("tsx", "typescriptreact"), ("jsx", "javascriptreact"), ("py", "python"), ("rs", "rust"), ("rb", "ruby"), ("kt", "kotlin"), ("kts", "kotlin"),
                ("yml", "yaml"), ("toml", "ini"), ("gitignore", "ini"), ("conf", "ini"), ("env", "ini"), ("xaml", "xml"), ("csproj", "xml"), ("props", "xml"), ("svg", "xml"), ("jsonl", "json"),
                ("jsonc", "json"), ("json5", "json"), ("cmd", "bat"), ("patch", "diff"), ("md", "markdown"), ("golang", "go"), ("h", "cpp"), ("hpp", "cpp"), ("c++", "cpp"), ("docker", "dockerfile")])
                if (languages.TryGetValue(id, out var known)) languages[word] = known;
        }

        IGrammar? GrammarOf(string language)
        {
            var word = languages.ContainsKey(language) ? language : Path.GetExtension(language).TrimStart('.') is { Length: > 0 } extension ? extension : Path.GetFileName(language);
            if (!languages.TryGetValue(word, out var id)) return null;
            if (grammars.TryGetValue(id, out var loaded)) return loaded;
            return grammars[id] = options.GetScopeByLanguageId(id) is { Length: > 0 } scope ? registry.LoadGrammar(scope) : null;
        }

        public IReadOnlyList<Run> Color(string code, string language)
        {
            if (GrammarOf(language) is not { } grammar) return [];
            var runs = new List<Run>();
            var watch = System.Diagnostics.Stopwatch.StartNew();
            IStateStack? stack = null;
            for (var at = 0; at <= code.Length && watch.Elapsed < BlockTime;)
            {
                var end = code.IndexOf('\n', at);
                if (end < 0) end = code.Length;
                var line = code[at..end];
                if (line.Length <= MaxLine)
                {
                    var read = grammar.TokenizeLine(line, stack, LineTime);
                    stack = read.RuleStack;
                    foreach (var token in read.Tokens)
                    {
                        var (from, to) = (Math.Min(token.StartIndex, line.Length), Math.Min(token.EndIndex, line.Length));
                        if (to <= from || ColorOf(token.Scopes) is not { } color) continue;
                        if (runs.Count > 0 && runs[^1] is var last && last.Color == color && last.Start + last.Length == at + from) runs[^1] = last with { Length = last.Length + to - from };
                        else runs.Add(new Run(at + from, to - from, color));
                    }
                }
                at = end + 1;
            }
            return runs;
        }

        string? ColorOf(List<string> scopes)
        {
            var key = string.Join(' ', scopes);
            if (colors.TryGetValue(key, out var known)) return known;
            string? color = null;
            foreach (var rule in theme.Match(scopes))
                if (color is null && rule.foreground > 0) color = theme.GetColor(rule.foreground);
            return colors[key] = color;
        }
    }
}
