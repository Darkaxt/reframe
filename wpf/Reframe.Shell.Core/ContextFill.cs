using System.Globalization;
using System.Text;
using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>How full a Claude Code thread's context is, from its transcript: the input of its last main-conversation
/// request (input, cache read and cache creation tokens), or, after a compaction with no request yet, what the
/// compaction left. Measured against the thread's own auto-compaction window when one is set
/// (CLAUDE_CODE_AUTO_COMPACT_WINDOW: a ChatGPT thread's model window from the Codex catalog, which Reframe puts in its
/// session settings), which is where the thread compacts. A Claude thread compacts at Claude Code's default for its
/// model, which Reframe cannot see: its tokens are shown without a percentage.</summary>
public sealed record ContextFill(long Tokens, long? Window, DateTimeOffset? At)
{
    /// <summary>How much of the end of the transcript is read: a turn's usage line is never far from the end.</summary>
    public const int TailBytes = 512 * 1024;

    public double? Percent => Window is > 0 ? Tokens * 100.0 / Window.Value : null;

    /// <summary>"43%" with a window, else "116k".</summary>
    public string Short => Percent is { } p ? $"{Math.Round(p):0}%" : Thousands(Tokens);

    public string Describe() =>
        $"Context: {Thousands(Tokens)} tokens" + (Window is { } w ? $" of the {Thousands(w)} auto-compaction window" : ", compacted at Claude Code's default for the model")
        + (At is { } at ? $"\nAs of {at.ToLocalTime():HH:mm}, from the transcript" : "\nFrom the transcript");

    static string Thousands(long tokens) => tokens >= 1000 ? $"{tokens / 1000.0:0}k" : tokens.ToString(CultureInfo.InvariantCulture);

    /// <summary>The fill read from the transcript's last <see cref="TailBytes"/>, or null when it has no usage there.</summary>
    public static ContextFill? Read(string transcript, long? window)
    {
        using var stream = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        var start = Math.Max(0, stream.Length - TailBytes);
        stream.Seek(start, SeekOrigin.Begin);
        var buffer = new byte[stream.Length - start];
        var read = 0;
        while (read < buffer.Length && stream.Read(buffer, read, buffer.Length - read) is var n && n > 0) read += n;
        var lines = Encoding.UTF8.GetString(buffer, 0, read).Split('\n');
        // The first line may be cut by the seek; it is skipped unless the whole file was read.
        return FromLines(start == 0 ? lines : lines.Skip(1), window);
    }

    /// <summary>The fill of the last line that tells one, read from the end.</summary>
    public static ContextFill? FromLines(IEnumerable<string> lines, long? window)
    {
        foreach (var line in lines.Reverse())
        {
            if (line.Length < 20 || (!line.Contains("\"usage\"", StringComparison.Ordinal) && !line.Contains("compact_boundary", StringComparison.Ordinal))) continue;
            try
            {
                using var doc = JsonDocument.Parse(line);
                var root = doc.RootElement;
                if (root.ValueKind != JsonValueKind.Object) continue;
                if (root.TryGetProperty("isSidechain", out var side) && side.ValueKind == JsonValueKind.True) continue;
                DateTimeOffset? at = root.TryGetProperty("timestamp", out var ts) && ts.ValueKind == JsonValueKind.String
                    && DateTimeOffset.TryParse(ts.GetString(), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var t) ? t : null;
                var type = root.TryGetProperty("type", out var ty) && ty.ValueKind == JsonValueKind.String ? ty.GetString() : null;
                if (type == "system" && root.TryGetProperty("subtype", out var sub) && sub.GetString() == "compact_boundary"
                    && root.TryGetProperty("compactMetadata", out var meta) && meta.ValueKind == JsonValueKind.Object
                    && meta.TryGetProperty("postTokens", out var post) && post.TryGetInt64(out var after) && after > 0)
                    return new ContextFill(after, window, at);
                if (type != "assistant" || !root.TryGetProperty("message", out var message) || message.ValueKind != JsonValueKind.Object
                    || !message.TryGetProperty("usage", out var usage) || usage.ValueKind != JsonValueKind.Object) continue;
                long Count(string key) => usage.TryGetProperty(key, out var v) && v.TryGetInt64(out var c) ? c : 0;
                var tokens = Count("input_tokens") + Count("cache_read_input_tokens") + Count("cache_creation_input_tokens");
                if (tokens > 0) return new ContextFill(tokens, window, at);
            }
            catch (JsonException)
            {
            }
        }
        return null;
    }

    /// <summary>A thread's auto-compaction window: CLAUDE_CODE_AUTO_COMPACT_WINDOW from the <c>env</c> of its session
    /// settings (<paramref name="sessionSettings"/>, the file Reframe starts it with), else of Claude Code's settings.json
    /// in <paramref name="home"/> (only that key is read); null when neither sets it. Reframe's own environment does not
    /// count: a Claude thread is started without its CLAUDE_CODE_AUTO_COMPACT_WINDOW.</summary>
    public static long? CompactWindow(string? sessionSettings, string home) =>
        WindowIn(sessionSettings) ?? WindowIn(Path.Combine(home, "settings.json"));

    static long? WindowIn(string? file)
    {
        try
        {
            if (file is null || !File.Exists(file)) return null;
            using var doc = JsonDocument.Parse(File.ReadAllText(file), new JsonDocumentOptions { CommentHandling = JsonCommentHandling.Skip, AllowTrailingCommas = true });
            return doc.RootElement.ValueKind == JsonValueKind.Object && doc.RootElement.TryGetProperty("env", out var env) && env.ValueKind == JsonValueKind.Object
                && env.TryGetProperty("CLAUDE_CODE_AUTO_COMPACT_WINDOW", out var value)
                ? Parse(value.ValueKind == JsonValueKind.String ? value.GetString() : value.ValueKind == JsonValueKind.Number ? value.GetRawText() : null)
                : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    static long? Parse(string? text) => long.TryParse(text?.Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out var n) && n > 0 ? n : null;
}
