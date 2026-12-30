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
    /// <summary>What names this row for as long as the transcript is read on: its line's id and its place in the line, or for a
    /// line without an id its place in what was read.</summary>
    public string Key { get; internal set; } = "";
}

/// <summary>A picture in a message: its base64 data, as the transcript holds it, or the file named in its place. A file is
/// whatever the text says: where it leads has to be told (<see cref="LocalFile"/>) before it is touched.</summary>
public sealed record ChatPicture(string? Data = null, string? File = null)
{
    /// <summary>The kind of picture its data is, as a file's ending.</summary>
    public string Ending => Data is null ? "" : Data.StartsWith("/9j/", StringComparison.Ordinal) ? ".jpg" : Data.StartsWith("R0lG", StringComparison.Ordinal) ? ".gif"
        : Data.StartsWith("UklG", StringComparison.Ordinal) ? ".webp" : ".png";
}

public sealed class UserMessageItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.UserMessage;
    public string Text { get; init; } = "";
    /// <summary>Only the text blocks of the message (without synthetic "[image]" placeholders inserted for picture
    /// blocks). Null when constructed directly in tests, in which case <see cref="UserText"/> falls back to <see cref="Text"/>.</summary>
    public string? Words { get; init; }
    /// <summary>The user's own text without synthetic picture placeholders (#945).</summary>
    public string UserText => Words ?? Text;
    /// <summary>Its pictures, in their order.</summary>
    public IReadOnlyList<ChatPicture> Images { get; init; } = [];
    /// <summary>It was sent while the session worked, and went into the running turn.</summary>
    public bool MidTurn { get; init; }
    /// <summary>The client's mark that the turn before it was interrupted.</summary>
    public bool Interrupts => Text.StartsWith("[Request interrupted", StringComparison.Ordinal);
}

public sealed class AssistantTextItem : ChatItem
{
    public override TranscriptItemKind Kind => TranscriptItemKind.AssistantText;
    public string Text { get; init; } = "";
    /// <summary>Not an answer: the client wrote here that a request failed, and this is the kind of failure it names.</summary>
    public string? Error { get; init; }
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
    /// <summary>The file, address or search it is about, where <see cref="Summary"/> has only the start of it.</summary>
    internal string? Whole { get; init; }
    /// <summary>What it is about, in full: to open, copy and tell apart from others.</summary>
    public string Target => Whole ?? Summary;
    /// <summary>The whole command or input, to read: a command first, then the other values by name.</summary>
    public string Input { get; init; } = "";
    /// <summary>For an edit or a write: the changed lines, each starting with "-" (removed) or "+" (added); empty for other calls.</summary>
    public IReadOnlyList<string> Diff { get; init; } = [];
    public int Added { get; init; }
    public int Removed { get; init; }
    public string? Result { get; private set; }
    public bool IsError { get; private set; }
    /// <summary>Counts what happened to it since it was read: a result, another one, a step of its subagent.</summary>
    public int Revision { get; private set; }

    internal void End(string result, bool error)
    {
        if (Result == result && IsError == error) return;
        (Result, IsError) = (result, error);
        Revision++;
    }

    internal void Changed() => Revision++;

    /// <summary>It is the same call as <paramref name="before"/>, read again.</summary>
    internal void GoesOn(ToolCallItem before)
    {
        (Result, IsError, Revision) = (before.Result, before.IsError, before.Revision + 1);
        Children.AddRange(before.Children);
    }

    public bool IsPending => Result is null;
    /// <summary>It ran and did not fail: a refused or failed edit changed nothing.</summary>
    public bool Succeeded => !IsPending && !IsError;
    /// <summary>The exit code a failed command's result starts with, when it does.</summary>
    public int? ExitCode => IsError && Result is { } r && r.StartsWith("Exit code ", StringComparison.Ordinal)
        && int.TryParse(r.AsSpan(10, Digits(r, 10)), out var code) ? code : null;
    /// <summary>The first line of a failed call that says something.</summary>
    public string ErrorLine => !IsError || Result is null ? "" : Result.Split('\n')
        .Select(l => l.Replace("<tool_use_error>", "").Replace("</tool_use_error>", "").Trim())
        .FirstOrDefault(l => l.Length > 0 && !(l.StartsWith("Exit code ", StringComparison.Ordinal) && Digits(l, 10) == l.Length - 10)) ?? "";

    static int Digits(string s, int from)
    {
        var n = from;
        while (n < s.Length && char.IsAsciiDigit(s[n])) n++;
        return n - from;
    }

    /// <summary>Subagent (sidechain) items spawned by this call, in arrival order. Flat, not grouped.</summary>
    public List<ChatItem> Children { get; } = new();
}

/// <summary>A message the client keeps in its queue, and when it got it.</summary>
public sealed record QueuedMessage(string Text, string? Timestamp);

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

    // The rows of each line read, and the list they are in: a line written again under its id replaces them.
    readonly Dictionary<string, (List<ChatItem> In, List<ChatItem> Rows)> placed = new();
    readonly List<QueuedMessage> queued = new();
    // A subagent's call -> the call that started the subagent.
    readonly Dictionary<string, string> within = new();
    int unnamed;

    public int MalformedLines { get; private set; }

    /// <summary>How many results there are whose calls are not in what was read.</summary>
    public int ResultsAlone => orphanResults.Count;

    /// <summary>The messages the client says it holds until the session can take them.</summary>
    public IReadOnlyList<QueuedMessage> Queued => queued;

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
        agyEnded.Clear();
        within.Clear();
        placed.Clear();
        queued.Clear();
        unnamed = 0;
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
            Place(ParseAgy(root, steps), top, steps);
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
                    produced.Add(new CompactionItem { Uuid = uuid, Timestamp = ts, Text = Str(root, "content") });
                else
                    produced.Add(new SystemNoticeItem { Uuid = uuid, Timestamp = ts, Text = Str(root, "content") ?? Str(root, "subtype") ?? "system", Bare = Str(root, "content") is null });
                break;
            case "queue-operation":
                Queue(root, ts);
                return;
            case "attachment":
                ParseAttachment(root, uuid, ts, produced);
                if (produced.Count == 0) return;
                break;
            case "user":
                if (Bool(root, "isCompactSummary"))
                    produced.Add(new CompactionItem { Uuid = uuid, Timestamp = ts, Text = MessageText(root) });
                else
                    ParseUser(root, uuid, ts, produced);
                // What the client adds for the model alone (a skill's text, a note on an image) is nobody's message.
                if (Bool(root, "isMeta")) produced.RemoveAll(i => i is UserMessageItem u && InjectedMessage.Parse(u.Text) is null);
                break;
            case "assistant":
                ParseAssistant(root, uuid, ts, produced);
                break;
            default:
                produced.Add(new UnknownItem { Uuid = uuid, Timestamp = ts, RawKind = type ?? "(none)" });
                break;
        }

        if (produced.Count == 0 && !isSide && (uuid is null || !placed.ContainsKey(uuid))) return;

        if (!isSide)
        {
            Place(uuid, top, produced);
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
            Place(uuid, owner.Children, produced);
            owner.Changed();
            foreach (var item in produced)
                if (item is ToolCallItem { Id.Length: > 0 } its) within[its.Id] = owner.Id;
            if (uuid is not null) owners[uuid] = owner;
        }
        else
        {
            Place(uuid, sidechain, produced);
        }
    }

    /// <summary>Puts a line's rows at the end of <paramref name="target"/>, or where the line's rows are when it was written before.</summary>
    void Place(string? id, List<ChatItem> target, List<ChatItem> rows)
    {
        var name = id ?? $"line{++unnamed}";
        for (var n = 0; n < rows.Count; n++) rows[n].Key = n == 0 ? name : $"{name}#{n}";
        if (id is not null && placed.TryGetValue(id, out var before))
        {
            var at = before.Rows.Count > 0 ? before.In.IndexOf(before.Rows[0]) : -1;
            before.In.RemoveAll(before.Rows.Contains);
            if (at < 0) before.In.AddRange(rows);
            else before.In.InsertRange(at, rows);
            placed[id] = (before.In, rows);
            return;
        }
        target.AddRange(rows);
        if (id is not null && rows.Count > 0) placed[id] = (target, rows);
    }

    /// <summary>A call read again keeps what is known of it: its result and its subagent's rows.</summary>
    void Known(ToolCallItem call)
    {
        if (call.Id.Length == 0) return;
        if (calls.TryGetValue(call.Id, out var before))
        {
            call.GoesOn(before);
            foreach (var (id, rows) in placed.Where(p => p.Value.In == before.Children).ToList()) placed[id] = (call.Children, rows.Rows);
            foreach (var id in owners.Where(o => o.Value == before).Select(o => o.Key).ToList()) owners[id] = call;
        }
        calls[call.Id] = call;
    }

    /// <summary>The client's queue: what was sent while the session worked and waits there.</summary>
    void Queue(JsonElement root, string? ts)
    {
        var text = Str(root, "content");
        switch (Str(root, "operation"))
        {
            case "enqueue" when text is not null:
                queued.Add(new QueuedMessage(text, ts));
                break;
            case "dequeue" or "remove":
                var at = text is null ? 0 : queued.FindIndex(q => q.Text == text);
                if (at >= 0 && at < queued.Count) queued.RemoveAt(at);
                break;
            case "popAll":
                queued.Clear();
                break;
        }
    }

    /// <summary>A message the client put into the running turn: it has no user line of its own.</summary>
    void ParseAttachment(JsonElement root, string? uuid, string? ts, List<ChatItem> produced)
    {
        if (!root.TryGetProperty("attachment", out var held) || Str(held, "type") != "queued_command" || !held.TryGetProperty("prompt", out var prompt)) return;
        var (text, words, images) = UserContent(prompt);
        if (text.Length > 0) produced.Add(new UserMessageItem { Uuid = uuid, Timestamp = ts ?? Str(held, "timestamp"), Text = text, Words = words, Images = images, MidTurn = true });
    }

    void ParseUser(JsonElement root, string? uuid, string? ts, List<ChatItem> produced)
    {
        if (!TryContent(root, out var content)) return;
        if (content.ValueKind == JsonValueKind.String)
        {
            var s = content.GetString();
            if (!string.IsNullOrWhiteSpace(s)) produced.Add(new UserMessageItem { Uuid = uuid, Timestamp = ts, Text = s, Words = s });
            return;
        }
        if (content.ValueKind != JsonValueKind.Array)
        {
            produced.Add(new UnknownItem { Uuid = uuid, Timestamp = ts, RawKind = "user" });
            return;
        }

        foreach (var block in content.EnumerateArray())
            if (Str(block, "type") == "tool_result") AttachResult(block);
        var (text, words, images) = UserContent(content);
        if (text.Length > 0) produced.Add(new UserMessageItem { Uuid = uuid, Timestamp = ts, Text = text, Words = words, Images = images });
    }

    /// <summary>A message's text (with "[image]" in the place of each picture), its text-only blocks (<c>Words</c>,
    /// without synthetic placeholders), and the pictures.</summary>
    static (string Text, string Words, List<ChatPicture> Images) UserContent(JsonElement content)
    {
        var text = new StringBuilder();
        var words = new StringBuilder();
        var images = new List<ChatPicture>();
        if (content.ValueKind == JsonValueKind.String)
        {
            var s = content.GetString() ?? "";
            return (s, s, images);
        }
        if (content.ValueKind != JsonValueKind.Array) return ("", "", images);
        foreach (var block in content.EnumerateArray())
        {
            switch (Str(block, "type"))
            {
                case "text":
                    var t = Str(block, "text");
                    // An image Reframe moved out of the transcript.
                    if (TranscriptImages.MovedFile(t) is { } moved)
                    {
                        if (text.Length > 0) text.Append('\n');
                        text.Append("[image]");
                        images.Add(new ChatPicture(File: moved));
                    }
                    else if (!string.IsNullOrEmpty(t))
                    {
                        if (text.Length > 0) text.Append('\n');
                        text.Append(t);
                        if (words.Length > 0) words.Append('\n');
                        words.Append(t);
                    }
                    break;
                case "image":
                    if (text.Length > 0) text.Append('\n');
                    text.Append("[image]");
                    if (block.TryGetProperty("source", out var source) && Str(source, "data") is { Length: > 0 } data) images.Add(new ChatPicture(data));
                    break;
            }
        }
        return (text.ToString(), words.ToString(), images);
    }

    void ParseAssistant(JsonElement root, string? uuid, string? ts, List<ChatItem> produced)
    {
        if (!TryContent(root, out var content)) return;
        var failure = Bool(root, "isApiErrorMessage") ? Str(root, "apiError") ?? Str(root, "error") ?? "unknown" : null;
        if (content.ValueKind == JsonValueKind.String)
        {
            var s = content.GetString();
            if (!string.IsNullOrWhiteSpace(s)) produced.Add(new AssistantTextItem { Uuid = uuid, Timestamp = ts, Text = s, Error = failure });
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
                    if (!string.IsNullOrWhiteSpace(t)) produced.Add(new AssistantTextItem { Uuid = uuid, Timestamp = ts, Text = t, Error = failure });
                    break;
                case "thinking":
                    var th = Str(block, "thinking");
                    if (!string.IsNullOrWhiteSpace(th)) produced.Add(new ThinkingItem { Uuid = uuid, Timestamp = ts, Text = th });
                    break;
                case "tool_use":
                    var id = Str(block, "id") ?? "";
                    var diff = block.TryGetProperty("input", out var edited) ? BuildDiff(Str(block, "name"), edited) : new EditLines();
                    var call = new ToolCallItem
                    {
                        Uuid = uuid,
                        Timestamp = ts,
                        Id = id,
                        Name = Str(block, "name") ?? "(tool)",
                        Summary = block.TryGetProperty("input", out var input) ? Summarize(input) : "",
                        Whole = WholeTarget(input, SummaryKeys),
                        Input = InputText(input),
                        Diff = diff.Lines,
                        Added = diff.Added,
                        Removed = diff.Removed,
                    };
                    if (id.Length > 0)
                    {
                        Known(call);
                        if (orphanResults.Remove(id, out var early)) call.End(early.Text, early.IsError);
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
    // The step that brought a call's result -> the call: written again, it is that call's result again.
    readonly Dictionary<string, string> agyEnded = new();

    static readonly Dictionary<string, string> AgyTools = new()
    {
        ["run_command"] = "Bash", ["read_file"] = "Read", ["view_file"] = "Read", ["write_file"] = "Write",
        ["write_to_file"] = "Write", ["replace_file_content"] = "Edit", ["multi_replace_file_content"] = "Edit", ["edit_file"] = "Edit",
        ["grep_search"] = "Grep", ["find_by_name"] = "Glob", ["list_dir"] = "Glob", ["read_url_content"] = "WebFetch",
        ["search_web"] = "WebSearch", ["invoke_subagent"] = "Agent",
    };

    static readonly string[] AgySummaryKeys = { "CommandLine", "Path", "AbsolutePath", "TargetFile", "Query", "SearchPath", "DirectoryPath", "Url", "Prompt", "Description" };

    /// <summary>One step's rows, and the id of the step.</summary>
    string ParseAgy(JsonElement root, List<ChatItem> produced)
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
                        var diff = AgyDiff(name, args);
                        var call = new ToolCallItem
                        {
                            Uuid = uuid, Timestamp = ts, Id = $"agy-{step}-{i++}", Name = AgyTools.GetValueOrDefault(name, name),
                            Summary = AgySummary(args), Whole = WholeTarget(args, AgySummaryKeys), Input = InputText(args), Diff = diff.Lines, Added = diff.Added, Removed = diff.Removed,
                        };
                        if (calls.TryGetValue(call.Id, out var before))
                        {
                            // The step written again: its waiting calls keep their place in the line.
                            var waiting = agyPending.Select(c => c == before ? call : c).ToList();
                            agyPending.Clear();
                            foreach (var c in waiting) agyPending.Enqueue(c);
                        }
                        else agyPending.Enqueue(call);
                        Known(call);
                        produced.Add(call);
                    }
                }
                break;
            case "ERROR_MESSAGE":
                produced.Add(new AssistantTextItem { Uuid = uuid, Timestamp = ts, Text = Str(root, "error") ?? content ?? "The request failed.", Error = "agy" });
                break;
            case "GENERIC":
                if (!(agyEnded.TryGetValue(uuid, out var had) && calls.TryGetValue(had, out var pending)) && !agyPending.TryDequeue(out pending)) break;
                if (step.Length > 0) agyEnded[uuid] = pending.Id;
                var result = string.Join('\n', (content ?? "").Replace("\r\n", "\n").Split('\n')
                    .SkipWhile(l => l.StartsWith("Created At:", StringComparison.Ordinal) || l.StartsWith("Completed At:", StringComparison.Ordinal)));
                var error = Str(root, "status") is "ERROR" or "INVALID";
                if (error && Str(root, "error") is { Length: > 0 } why) result = result.Length > 0 ? why + "\n" + result : why;
                pending.End(result, error);
                break;
        }
        return uuid;
    }

    static string AgySummary(JsonElement args)
    {
        if (args.ValueKind != JsonValueKind.Object) return "";
        foreach (var key in AgySummaryKeys)
            if (Str(args, key) is { Length: > 0 } s)
            {
                s = s.Replace("\r", " ").Replace("\n", " ");
                return s.Length > SummaryLength ? s[..SummaryLength] + "..." : s;
            }
        return Summarize(args);
    }

    static EditLines AgyDiff(string tool, JsonElement args)
    {
        var diff = new EditLines();
        void Replaced(JsonElement chunk)
        {
            diff.Add('-', Str(chunk, "TargetContent"));
            diff.Add('+', Str(chunk, "ReplacementContent"));
        }
        void Edited(JsonElement edit)
        {
            diff.Add('-', Str(edit, "Target"));
            diff.Add('+', Str(edit, "Replacement"));
        }
        if (args.ValueKind != JsonValueKind.Object) return diff;
        switch (tool)
        {
            case "write_file" or "write_to_file":
                diff.Add('+', Str(args, "Content") ?? Str(args, "CodeContent"));
                break;
            case "replace_file_content" or "multi_replace_file_content":
                Replaced(args);
                if (args.TryGetProperty("ReplacementChunks", out var chunks) && chunks.ValueKind == JsonValueKind.Array)
                    foreach (var chunk in chunks.EnumerateArray()) Replaced(chunk);
                break;
            case "edit_file":
                Edited(args);
                if (args.TryGetProperty("Edits", out var edits) && edits.ValueKind == JsonValueKind.Array)
                    foreach (var edit in edits.EnumerateArray()) Edited(edit);
                break;
        }
        return diff;
    }

    void AttachResult(JsonElement block)
    {
        string? id = Str(block, "tool_use_id");
        if (id is null) return;
        string text = block.TryGetProperty("content", out var c) ? ContentText(c) : "";
        bool isError = Bool(block, "is_error");
        if (calls.TryGetValue(id, out var call))
        {
            call.End(text, isError);
            if (within.TryGetValue(id, out var starter) && calls.TryGetValue(starter, out var over)) over.Changed();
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

    /// <summary>The target of a call when its summary is cut; a command or a prompt is no target.</summary>
    static string? WholeTarget(JsonElement input, string[] keys)
    {
        if (input.ValueKind != JsonValueKind.Object || keys.FirstOrDefault(k => !string.IsNullOrWhiteSpace(Str(input, k))) is not { } key) return null;
        if (key.ToLowerInvariant() is "command" or "commandline" or "prompt" or "description" or "pattern") return null;
        return Str(input, key) is { Length: > SummaryLength } whole ? whole.Replace('\r', ' ').Replace('\n', ' ') : null;
    }

    const int SummaryLength = 200;

    static string Summarize(JsonElement input)
    {
        string text = "";
        if (input.ValueKind == JsonValueKind.Object)
        {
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
        return text.Length > SummaryLength ? text[..SummaryLength] + "..." : text;
    }

    /// <summary>A call's whole input as text: a command first and without its name, then each value under its name.</summary>
    static string InputText(JsonElement input)
    {
        if (input.ValueKind == JsonValueKind.String) return input.GetString() ?? "";
        if (input.ValueKind != JsonValueKind.Object) return input.ValueKind == JsonValueKind.Undefined ? "" : input.GetRawText();
        static bool Command(JsonProperty p) => p.Name is "command" or "CommandLine";
        var values = input.EnumerateObject().OrderBy(p => Command(p) ? 0 : 1).ToList();
        var text = new StringBuilder();
        foreach (var p in values)
        {
            var value = p.Value.ValueKind == JsonValueKind.String ? p.Value.GetString()!.Replace("\r\n", "\n") : p.Value.GetRawText();
            if (text.Length > 0) text.Append('\n');
            if (!Command(p) && values.Count > 1) text.Append(p.Name).Append(value.Contains('\n') ? ":\n" : ": ");
            text.Append(value);
        }
        return text.ToString();
    }

    /// <summary>The lines an Edit, MultiEdit or Write changed, as "-old" and "+new" lines, and how many there are of each.</summary>
    sealed class EditLines
    {
        public List<string> Lines { get; } = [];
        public int Added { get; private set; }
        public int Removed { get; private set; }

        public void Add(char sign, string? text)
        {
            if (string.IsNullOrEmpty(text)) return;
            foreach (var l in text.Replace("\r\n", "\n").TrimEnd('\n').Split('\n'))
            {
                if (sign == '+') Added++;
                else Removed++;
                Lines.Add(sign + l);
            }
        }
    }

    static EditLines BuildDiff(string? tool, JsonElement input)
    {
        var diff = new EditLines();
        if (input.ValueKind != JsonValueKind.Object) return diff;
        switch (tool)
        {
            case "Edit":
                diff.Add('-', Str(input, "old_string"));
                diff.Add('+', Str(input, "new_string"));
                break;
            case "MultiEdit" when input.TryGetProperty("edits", out var edits) && edits.ValueKind == JsonValueKind.Array:
                foreach (var e in edits.EnumerateArray())
                {
                    diff.Add('-', Str(e, "old_string"));
                    diff.Add('+', Str(e, "new_string"));
                }
                break;
            case "Write":
                diff.Add('+', Str(input, "content"));
                break;
        }
        return diff;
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
        result.Add(new ToolGroupItem { Key = "group:" + run[0].Key, Uuid = run[0].Uuid, Timestamp = run[0].Timestamp, Calls = run.ToArray(), Label = Label(run) });
        run.Clear();
    }

    static string Label(List<ToolCallItem> run)
    {
        int n = run.Count;
        string Plural(string one, string many) => n == 1 ? one : many;
        if (run.All(c => c.Name == "Bash"))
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
