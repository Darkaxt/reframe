using System.Text;
using System.Text.Json;

namespace Reframe.Shell.Core;

public enum TranscriptItemKind { UserMessage, AssistantText, Thinking, ToolCall, ToolGroup, Compaction, SystemNotice, Unknown }

/// <summary>One row of the chat view.</summary>
public abstract class ChatItem
{
    public abstract TranscriptItemKind Kind { get; }
    public string? Uuid { get; init; }
    public string? Timestamp { get; init; }
}

public sealed class UserMessageItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.UserMessage;
    public string Text { get; init; } = "";
    /// <summary>Pasted images: base64 data of each (the transcript holds them inline).</summary>
    public IReadOnlyList<string> Images { get; init; } = [];
    public IReadOnlySet<int>? MovedImages { get; init; }
}

public sealed class AssistantTextItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.AssistantText;
    public string Text { get; init; } = "";
}

public sealed class ThinkingItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.Thinking;
    public string Text { get; init; } = "";
}

public sealed class CompactionItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.Compaction;
    public string? Text { get; init; }
}

public sealed class SystemNoticeItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.SystemNotice;
    public string Text { get; init; } = "";
    /// <summary>The line had no content of its own (stop_hook_summary, turn_duration): Text is only its subtype name.</summary>
    public bool Bare { get; init; }
}

/// <summary>A shape the model does not know: a generic row showing the raw type name.</summary>
public sealed class UnknownItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.Unknown;
    public string RawKind { get; init; } = "";
}

/// <summary>A tool call. Result stays null while the call is pending. Mutated in place when the result arrives.</summary>
public sealed class ToolCallItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.ToolCall;
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    /// <summary>Short text for the collapsed row (command, file path, pattern ...).</summary>
    public string Summary { get; init; } = "";
    public string? SearchQuery { get; init; }
    /// <summary>For an edit or a write: the changed lines, each starting with "-" (removed) or "+" (added); empty for other calls.</summary>
    public IReadOnlyList<string> Diff { get; init; } = [];
    public string? Result { get; internal set; }
    public bool IsError { get; internal set; }
    public bool IsPending => Result is null;
    /// <summary>Subagent (sidechain) items spawned by this call, in arrival order. Flat, not grouped.</summary>
    public List<ChatItem> Children { get; } = new();
}

/// <summary>Consecutive tool calls folded into one row.</summary>
public sealed class ToolGroupItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.ToolGroup;
    public string Label { get; init; } = "";
    public IReadOnlyList<ToolCallItem> Calls { get; init; } = Array.Empty<ToolCallItem>();
}

/// <summary>
/// Incremental model of a transcript. Feed it lines with <see cref="Append"/>; read <see cref="Items"/>. Not thread safe.
/// Sidechain choice: a sidechain line is nested as Children of the Task/Agent tool call that spawned it, found by
/// following parentUuid to the assistant line holding that call (and onward through earlier sidechain lines).
/// When no such call is found the items go to the flat <see cref="SidechainItems"/> list.
/// </summary>
public sealed class TranscriptModel
{
    readonly List<ChatItem> top = new();
    readonly List<ChatItem> sidechain = new();
    readonly Dictionary<string, ToolCallItem> calls = new();
    readonly Dictionary<string, (string Text, bool IsError)> orphanResults = new();
    // uuid of a line -> the Task/Agent call that owns it (assistant line with the call, or a sidechain line below it)
    readonly Dictionary<string, ToolCallItem> owners = new();

    public int MalformedLines { get; private set; }

    /// <summary>Sidechain items that could not be tied to a parent tool call.</summary>
    public IReadOnlyList<ChatItem> SidechainItems => sidechain.ToArray();

    /// <summary>Top-level items with consecutive tool calls folded into groups. A snapshot; later appends do not change the list (tool call objects do update).</summary>
    public IReadOnlyList<ChatItem> Items => BuildItems();

    public void Reset()
    {
        top.Clear();
        sidechain.Clear();
        calls.Clear();
        orphanResults.Clear();
        owners.Clear();
        agyPending.Clear();
        MalformedLines = 0;
    }

    public void Append(IEnumerable<string> lines)
    {
        foreach (var line in lines)
        {
            if (string.IsNullOrWhiteSpace(line)) continue;
            try
            {
                AppendLine(line);
            }
            catch (Exception)
            {
                MalformedLines++;
            }
        }
    }

    void AppendLine(string line)
    {
        using var doc = JsonDocument.Parse(line);
        var root = doc.RootElement;
        if (root.ValueKind != JsonValueKind.Object)
        {
            MalformedLines++;
            return;
        }

        // Google's Antigravity CLI (a Gemini thread): numbered steps.
        if (root.TryGetProperty("step_index", out _))
        {
            var steps = new List<ChatItem>();
            ParseAgy(root, steps);
            top.AddRange(steps);
            return;
        }

        string? type = Str(root, "type");
        string? uuid = Str(root, "uuid");
        string? parent = Str(root, "parentUuid");
        string? ts = Str(root, "timestamp");
        bool isSide = Bool(root, "isSidechain");

        var produced = new List<ChatItem>();
        switch (type)
        {
            case "summary":
                produced.Add(new CompactionItem { Uuid = uuid, Timestamp = ts, Text = Str(root, "summary") });
                break;
            case "system":
                if (Str(root, "subtype") == "compact_boundary")
                {
                    if (root.TryGetProperty("agentReviewResults", out var results) && results.ValueKind == JsonValueKind.Object &&
                        results.TryGetProperty("content", out var blocks) && blocks.ValueKind == JsonValueKind.Array)
                        foreach (var result in blocks.EnumerateArray())
                            if (Str(result, "type") == "tool_result") AttachResult(result, root);
                    produced.Add(new CompactionItem { Uuid = uuid, Timestamp = ts, Text = Str(root, "content") });
                }
                else if (Str(root, "subtype") == "agent_plan_review" && root.TryGetProperty("agentPlan", out var snapshot)
                    && snapshot.ValueKind == JsonValueKind.Object && snapshot.TryGetProperty("review", out var review)
                    && Str(review, "report") is { } report)
                {
                    produced.Add(new ToolCallItem { Uuid = uuid, Timestamp = ts, Id = uuid ?? "", Name = "Plan review (advisory)",
                        Summary = report.Split('\n', 2)[0], Result = report });
                }
                else if (Str(root, "subtype") == "agent_plan" && root.TryGetProperty("agentPlan", out var planState))
                    produced.Add(new SystemNoticeItem { Uuid = uuid, Timestamp = ts, Text = Bool(planState, "active") ? "Planning · session://plan.md" : "Left planning without approval" });
                else if (Str(root, "subtype") == "agent_diagnostics" && root.TryGetProperty("message", out var feedback)
                    && Str(feedback, "content") is { } reminder && reminder.Split("<new-diagnostics>", 2) is [_, var payload])
                {
                    var details = payload.Split("</new-diagnostics>", 2)[0];
                    produced.Add(new ToolCallItem { Uuid = uuid, Timestamp = ts, Id = "diagnostics:" + uuid,
                        Name = "LSP diagnostics", Summary = details.Split('\n', 2)[0], Result = details });
                }
                else
                    produced.Add(new SystemNoticeItem { Uuid = uuid, Timestamp = ts, Text = Str(root, "content") ?? Str(root, "subtype") ?? "system", Bare = Str(root, "content") is null });
                break;
            case "user":
                if (Bool(root, "isCompactSummary"))
                    produced.Add(new CompactionItem { Uuid = uuid, Timestamp = ts, Text = MessageText(root) });
                else
                    ParseUser(root, uuid, ts, produced);
                break;
            case "assistant":
                ParseAssistant(root, uuid, ts, produced);
                break;
            default:
                produced.Add(new UnknownItem { Uuid = uuid, Timestamp = ts, RawKind = type ?? "(none)" });
                break;
        }

        if (produced.Count == 0 && !isSide) return;

        if (!isSide)
        {
            top.AddRange(produced);
            // Remember which Task/Agent call this line holds, so sidechain lines can find it.
            if (uuid is not null)
            {
                foreach (var item in produced)
                    if (item is ToolCallItem c && IsSubagentTool(c.Name)) owners[uuid] = c;
            }
            return;
        }

        ToolCallItem? owner = null;
        if (parent is not null) owners.TryGetValue(parent, out owner);
        if (owner is not null)
        {
            owner.Children.AddRange(produced);
            if (uuid is not null) owners[uuid] = owner;
        }
        else
        {
            sidechain.AddRange(produced);
        }
    }

    void ParseUser(JsonElement root, string? uuid, string? ts, List<ChatItem> produced)
    {
        if (!TryContent(root, out var content)) return;
        if (content.ValueKind == JsonValueKind.String)
        {
            var s = content.GetString();
            if (!string.IsNullOrWhiteSpace(s)) produced.Add(new UserMessageItem { Uuid = uuid, Timestamp = ts, Text = s });
            return;
        }
        if (content.ValueKind != JsonValueKind.Array)
        {
            produced.Add(new UnknownItem { Uuid = uuid, Timestamp = ts, RawKind = "user" });
            return;
        }

        var text = new StringBuilder();
        var images = new List<string>();
        HashSet<int>? files = null;
        var toolResults = content.EnumerateArray().Any(b => Str(b, "type") == "tool_result");
        foreach (var block in content.EnumerateArray())
        {
            if (block.ValueKind != JsonValueKind.Object) continue;
            switch (Str(block, "type"))
            {
                case "tool_result":
                    AttachResult(block, root);
                    break;
                case "text":
                    var t = Str(block, "text");
                    // An image Reframe moved out of the transcript: shown from its file (ChatView's Picture takes either).
                    if (TranscriptImages.MovedFile(t) is { } moved)
                    {
                        if (toolResults) break;
                        if (text.Length > 0) text.Append('\n');
                        text.Append("[image]");
                        (files ??= []).Add(images.Count);
                        images.Add(moved);
                    }
                    else if (!string.IsNullOrEmpty(t))
                    {
                        if (text.Length > 0) text.Append('\n');
                        text.Append(t);
                    }
                    break;
                case "image":
                    if (toolResults) break;
                    if (text.Length > 0) text.Append('\n');
                    if (block.TryGetProperty("source", out var source) && source.ValueKind == JsonValueKind.Object
                        && Str(source, "type") == "base64" && Str(source, "media_type") is "image/png" or "image/jpeg" or "image/webp" or "image/gif"
                        && Str(source, "data") is { Length: > 0 and <= 5242880 } data)
                    {
                        text.Append("[image]");
                        images.Add(data);
                    }
                    else text.Append("[Unsupported image]");
                    break;
                case "document" or "audio" or "video":
                    if (text.Length > 0) text.Append('\n');
                    text.Append("[Unsupported media]");
                    break;
            }
        }
        if (text.Length > 0) produced.Add(new UserMessageItem { Uuid = uuid, Timestamp = ts, Text = text.ToString(), Images = images, MovedImages = files });
    }

    void ParseAssistant(JsonElement root, string? uuid, string? ts, List<ChatItem> produced)
    {
        if (!TryContent(root, out var content)) return;
        if (content.ValueKind == JsonValueKind.String)
        {
            var s = content.GetString();
            if (!string.IsNullOrWhiteSpace(s)) produced.Add(new AssistantTextItem { Uuid = uuid, Timestamp = ts, Text = s });
            return;
        }
        if (content.ValueKind != JsonValueKind.Array)
        {
            produced.Add(new UnknownItem { Uuid = uuid, Timestamp = ts, RawKind = "assistant" });
            return;
        }

        foreach (var block in content.EnumerateArray())
        {
            if (block.ValueKind != JsonValueKind.Object) continue;
            string? bt = Str(block, "type");
            switch (bt)
            {
                case "text":
                    var t = Str(block, "text");
                    if (!string.IsNullOrWhiteSpace(t)) produced.Add(new AssistantTextItem { Uuid = uuid, Timestamp = ts, Text = t });
                    break;
                case "thinking":
                    var th = Str(block, "thinking");
                    if (!string.IsNullOrWhiteSpace(th)) produced.Add(new ThinkingItem { Uuid = uuid, Timestamp = ts, Text = th });
                    break;
                case "tool_use":
                    var id = Str(block, "id") ?? "";
                    var call = new ToolCallItem
                    {
                        Uuid = uuid,
                        Timestamp = ts,
                        Id = id,
                        Name = Str(block, "name") ?? "(tool)",
                        Summary = block.TryGetProperty("input", out var input) ? Summarize(input, Str(block, "name")) : "",
                        SearchQuery = Str(block, "name") == "WebSearch" ? Str(input, "query") : null,
                        Diff = block.TryGetProperty("input", out var edited) ? BuildDiff(Str(block, "name"), edited) : [],
                    };
                    if (id.Length > 0)
                    {
                        calls[id] = call;
                        if (orphanResults.Remove(id, out var early))
                        {
                            call.Result = early.Text;
                            call.IsError = early.IsError;
                        }
                    }
                    produced.Add(call);
                    break;
                default:
                    produced.Add(new UnknownItem { Uuid = uuid, Timestamp = ts, RawKind = bt ?? "(none)" });
                    break;
            }
        }
    }

    // ---- Antigravity CLI (agy) ----

    // The calls of a step waiting for their results (each GENERIC step after it answers the next one).
    readonly Queue<ToolCallItem> agyPending = new();

    static readonly Dictionary<string, string> AgyTools = new()
    {
        ["run_command"] = "Bash", ["read_file"] = "Read", ["view_file"] = "Read", ["write_file"] = "Write",
        ["write_to_file"] = "Write", ["replace_file_content"] = "Edit", ["multi_replace_file_content"] = "Edit",
        ["grep_search"] = "Grep", ["find_by_name"] = "Glob", ["list_dir"] = "Glob", ["read_url_content"] = "WebFetch",
        ["search_web"] = "WebSearch", ["invoke_subagent"] = "Agent",
    };

    static readonly string[] AgySummaryKeys = { "CommandLine", "Path", "AbsolutePath", "TargetFile", "Query", "SearchPath", "DirectoryPath", "Url", "Prompt", "Description" };

    void ParseAgy(JsonElement root, List<ChatItem> produced)
    {
        var step = root.TryGetProperty("step_index", out var n) && n.ValueKind == JsonValueKind.Number ? n.GetRawText() : "";
        var uuid = "agy-" + step;
        var ts = Str(root, "created_at");
        var content = Str(root, "content");
        switch (Str(root, "type"))
        {
            case "USER_INPUT":
                var text = content ?? "";
                var open = text.IndexOf("<USER_REQUEST>", StringComparison.Ordinal);
                var close = text.IndexOf("</USER_REQUEST>", StringComparison.Ordinal);
                if (open >= 0 && close > open) text = text[(open + "<USER_REQUEST>".Length)..close];
                text = text.Trim();
                if (text.Length > 0) produced.Add(new UserMessageItem { Uuid = uuid, Timestamp = ts, Text = text });
                break;
            case "PLANNER_RESPONSE":
                if (!string.IsNullOrWhiteSpace(content)) produced.Add(new AssistantTextItem { Uuid = uuid, Timestamp = ts, Text = content });
                if (root.TryGetProperty("tool_calls", out var tools) && tools.ValueKind == JsonValueKind.Array)
                {
                    var i = 0;
                    foreach (var tool in tools.EnumerateArray())
                    {
                        var name = Str(tool, "name") ?? "(tool)";
                        var args = tool.TryGetProperty("args", out var a) ? a : default;
                        var call = new ToolCallItem
                        {
                            Uuid = uuid, Timestamp = ts, Id = $"agy-{step}-{i++}", Name = AgyTools.GetValueOrDefault(name, name),
                            Summary = AgySummary(args), Diff = AgyDiff(name, args),
                        };
                        agyPending.Enqueue(call);
                        produced.Add(call);
                    }
                }
                break;
            case "GENERIC":
                if (!agyPending.TryDequeue(out var pending)) break;
                var result = string.Join('\n', (content ?? "").Replace("\r\n", "\n").Split('\n')
                    .SkipWhile(l => l.StartsWith("Created At:", StringComparison.Ordinal) || l.StartsWith("Completed At:", StringComparison.Ordinal)));
                var error = Str(root, "status") == "ERROR";
                if (error && Str(root, "error") is { Length: > 0 } why) result = result.Length > 0 ? why + "\n" + result : why;
                pending.Result = result;
                pending.IsError = error;
                break;
        }
    }

    static string AgySummary(JsonElement args)
    {
        if (args.ValueKind != JsonValueKind.Object) return "";
        foreach (var key in AgySummaryKeys)
            if (Str(args, key) is { Length: > 0 } s)
            {
                s = s.Replace("\r", " ").Replace("\n", " ");
                return s.Length > 200 ? s[..200] + "..." : s;
            }
        return Summarize(args);
    }

    static List<string> AgyDiff(string tool, JsonElement args)
    {
        var lines = new List<string>();
        void Add(char sign, string? text)
        {
            if (string.IsNullOrEmpty(text)) return;
            foreach (var l in text.Replace("\r\n", "\n").TrimEnd('\n').Split('\n'))
                if (lines.Count < MaxDiffLines) lines.Add(sign + l);
        }
        void Replaced(JsonElement chunk)
        {
            Add('-', Str(chunk, "TargetContent"));
            Add('+', Str(chunk, "ReplacementContent"));
        }
        if (args.ValueKind != JsonValueKind.Object) return lines;
        switch (tool)
        {
            case "write_file" or "write_to_file":
                Add('+', Str(args, "Content") ?? Str(args, "CodeContent"));
                break;
            case "replace_file_content" or "multi_replace_file_content":
                Replaced(args);
                if (args.TryGetProperty("ReplacementChunks", out var chunks) && chunks.ValueKind == JsonValueKind.Array)
                    foreach (var chunk in chunks.EnumerateArray()) Replaced(chunk);
                break;
        }
        return lines;
    }

    void AttachResult(JsonElement block, JsonElement root)
    {
        string? id = Str(block, "tool_use_id");
        if (id is null) return;
        string text = block.TryGetProperty("content", out var c) ? ContentText(c) : "";
        bool isError = Bool(block, "is_error");
        if (!isError && root.TryGetProperty("agentLanguage", out var metadata) && metadata.ValueKind == JsonValueKind.Object
            && metadata.TryGetProperty(id, out var language) && language.ValueKind == JsonValueKind.Object
            && Str(language, "heading") is { } heading && Str(language, "summary") is { } summary)
            text = $"{heading}\n{summary}\n{text}";
        if (calls.TryGetValue(id, out var call))
        {
            call.Result = text;
            call.IsError = isError;
        }
        else
        {
            orphanResults[id] = (text, isError);
        }
    }

    // ---- helpers ----

    static bool TryContent(JsonElement root, out JsonElement content)
    {
        content = default;
        return root.TryGetProperty("message", out var msg) && msg.ValueKind == JsonValueKind.Object
            && msg.TryGetProperty("content", out content);
    }

    static string? MessageText(JsonElement root) =>
        TryContent(root, out var c) ? ContentText(c) : null;

    static string ContentText(JsonElement c)
    {
        if (c.ValueKind == JsonValueKind.String) return c.GetString() ?? "";
        if (c.ValueKind != JsonValueKind.Array) return "";
        var sb = new StringBuilder();
        foreach (var part in c.EnumerateArray())
        {
            if (part.ValueKind == JsonValueKind.String)
            {
                if (sb.Length > 0) sb.Append('\n');
                sb.Append(part.GetString());
            }
            else if (part.ValueKind == JsonValueKind.Object && Str(part, "type") == "text" && Str(part, "text") is { } t)
            {
                if (sb.Length > 0) sb.Append('\n');
                sb.Append(t);
            }
        }
        return sb.ToString();
    }

    static string? Str(JsonElement e, string name) =>
        e.ValueKind == JsonValueKind.Object && e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;

    static bool Bool(JsonElement e, string name) =>
        e.ValueKind == JsonValueKind.Object && e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.True;

    static readonly string[] SummaryKeys = { "command", "file_path", "notebook_path", "path", "pattern", "url", "query", "description", "prompt" };

    // Display argv boundaries, not shell syntax. Keep punctuation readable,
    // but never let directional formatting reorder the displayed command.
    static string Argument(string value)
    {
        static bool Escape(char c) => char.IsControl(c) || char.GetUnicodeCategory(c) == System.Globalization.UnicodeCategory.Format;
        if (value.Length > 0 && !value.Any(c => char.IsWhiteSpace(c) || Escape(c) || c == '"')) return value;
        var text = new StringBuilder("\"");
        foreach (var c in value)
        {
            if (Escape(c) || c is '\u2028' or '\u2029') text.Append($"\\u{(int)c:X4}");
            else
            {
                if (c is '\\' or '"') text.Append('\\');
                text.Append(c);
            }
        }
        return text.Append('"').ToString();
    }

    static string Summarize(JsonElement input, string? tool = null)
    {
        string text = "";
        if (input.ValueKind == JsonValueKind.Object)
        {
            if (tool == "LSP")
                return $"{Str(input, "operation")} · {Str(input, "filePath")}";
            if (tool == "WebSearch" && Str(input, "query") is string query)
            {
                var prefix = string.Concat(query.EnumerateRunes().Take(50));
                return prefix.Length == query.Length ? query : prefix + "…";
            }
            if (tool == "Exec" && Str(input, "executable") is string exe &&
                input.TryGetProperty("args", out var args) && args.ValueKind == JsonValueKind.Array)
            {
                var line = new StringBuilder(Argument(exe));
                foreach (var arg in args.EnumerateArray())
                {
                    if (line.Length > 200) break;
                    line.Append(' ').Append(arg.ValueKind == JsonValueKind.String ? Argument(arg.GetString()!) : arg.GetRawText());
                }
                text = line.ToString();
            }
            foreach (var key in SummaryKeys)
            {
                var s = Str(input, key);
                if (!string.IsNullOrWhiteSpace(s)) { text = s; break; }
            }
            if (text.Length == 0) text = input.GetRawText();
        }
        else if (input.ValueKind == JsonValueKind.String)
        {
            text = input.GetString() ?? "";
        }
        text = text.Replace("\r", " ").Replace("\n", " ");
        return text.Length > 200 ? text.Substring(0, 200) + "..." : text;
    }

    const int MaxDiffLines = 200;

    /// <summary>The lines an Edit, MultiEdit or Write changed, as "-old" and "+new" lines (at most 200).</summary>
    static List<string> BuildDiff(string? tool, JsonElement input)
    {
        var lines = new List<string>();
        void Add(char sign, string? text)
        {
            if (string.IsNullOrEmpty(text)) return;
            foreach (var l in text.Replace("\r\n", "\n").TrimEnd('\n').Split('\n'))
                if (lines.Count < MaxDiffLines) lines.Add(sign + l);
        }
        if (input.ValueKind != JsonValueKind.Object) return lines;
        switch (tool)
        {
            case "Edit":
                Add('-', Str(input, "old_string"));
                Add('+', Str(input, "new_string"));
                break;
            case "MultiEdit" when input.TryGetProperty("edits", out var edits) && edits.ValueKind == JsonValueKind.Array:
                foreach (var e in edits.EnumerateArray())
                {
                    Add('-', Str(e, "old_string"));
                    Add('+', Str(e, "new_string"));
                }
                break;
            case "Write":
                Add('+', Str(input, "content"));
                break;
        }
        return lines;
    }

    static bool IsSubagentTool(string name) => name is "Task" or "Agent";

    List<ChatItem> BuildItems()
    {
        var result = new List<ChatItem>();
        var run = new List<ToolCallItem>();
        foreach (var item in top)
        {
            if (item is ToolCallItem call)
            {
                run.Add(call);
                continue;
            }
            Flush(run, result);
            result.Add(item);
        }
        Flush(run, result);
        return result;
    }

    static void Flush(List<ToolCallItem> run, List<ChatItem> result)
    {
        if (run.Count == 0) return;
        result.Add(new ToolGroupItem { Uuid = run[0].Uuid, Timestamp = run[0].Timestamp, Calls = run.ToArray(), Label = Label(run) });
        run.Clear();
    }

    static string Label(List<ToolCallItem> run)
    {
        int n = run.Count;
        string Plural(string one, string many) => n == 1 ? one : many;
        if (run.All(c => c.Name is "Bash" or "PowerShell" or "Exec" or "Monitor"))
            return $"Ran {n} " + Plural("command", "commands");
        if (run.All(c => c.Name is "Edit" or "Write" or "MultiEdit" or "NotebookEdit"))
            return $"Edited {n} " + Plural("file", "files");
        if (run.All(c => c.Name == "Read"))
            return $"Read {n} " + Plural("file", "files");
        if (run.All(c => c.Name is "Grep" or "Glob"))
            return $"Searched {n} " + Plural("time", "times");
        return $"Used {n} " + Plural("tool", "tools");
    }
}
