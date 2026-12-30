namespace Reframe.Shell.Core;

/// <summary>A "user" line in the transcript that the user did not type: another session's message or a scheduled task's
/// prompt. The chat view shows these as a card of their own, not as the user's bubble.</summary>
public sealed record InjectedMessage(string Title, string Body)
{
    const string CrossStart = "<cross-session-message";
    const string CrossEnd = "</cross-session-message>";

    public static InjectedMessage? Parse(string text)
    {
        var trimmed = PastedText.UnwrapSingle(text).TrimStart();
        if (trimmed.StartsWith("Another Claude session sent a message", StringComparison.Ordinal) && trimmed.IndexOf(CrossStart, StringComparison.Ordinal) is var open and >= 0)
        {
            var tagEnd = trimmed.IndexOf('>', open);
            if (tagEnd < 0) return null;
            var tag = trimmed[open..tagEnd];
            var end = trimmed.IndexOf(CrossEnd, tagEnd, StringComparison.Ordinal);
            var body = (end < 0 ? trimmed[(tagEnd + 1)..] : trimmed[(tagEnd + 1)..end]).Trim();
            var name = Attribute(tag, "from-name");
            return new InjectedMessage(name is { Length: > 0 } ? $"Message from {name}" : "Message from another session", body);
        }
        if (trimmed.StartsWith("[Reframe scheduled task:", StringComparison.Ordinal) && trimmed.IndexOf("]\n", StringComparison.Ordinal) is var close and > 0)
        {
            var head = trimmed[1..close];
            var title = head["Reframe scheduled task:".Length..].Trim();
            var paren = title.LastIndexOf(" (", StringComparison.Ordinal);
            if (paren > 0 && title.EndsWith(')')) title = title[..paren];
            return new InjectedMessage($"Scheduled task: {title}", trimmed[(close + 2)..].Trim());
        }
        if (trimmed.StartsWith("<task-notification>", StringComparison.Ordinal))
        {
            var summary = Tag(trimmed, "summary");
            var status = Tag(trimmed, "status");
            var title = summary ?? (status is { Length: > 0 } ? $"Background task {status}" : "Background task");
            return new InjectedMessage(title, "");
        }
        return PromptHistory.IsReframesUnwrapped(trimmed) ? FromReframe(trimmed) : null;
    }

    /// <summary>What Reframe typed in: another thread's message, or a note of its own. Its first line, in brackets, says which.</summary>
    static InjectedMessage FromReframe(string text)
    {
        var close = text.IndexOf("]\n", StringComparison.Ordinal);
        var (head, body) = close > 0 ? (text[1..close], text[(close + 2)..].Trim()) : (text.TrimEnd().TrimStart('[').TrimEnd(']'), "");
        const string Named = "Reframe thread \"";
        if (SenderName(head, Named) is { Length: > 0 } sender)
            return new InjectedMessage("Message from " + sender, body.Length > 0 ? body : head);
        if (head.StartsWith("Reframe: a scheduled job of the thread ", StringComparison.Ordinal))
        {
            var words = string.Join(' ', body.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
            var title = words.Length > 90 ? words[..89] + "…" : words;
            return new InjectedMessage(title.Length > 0 ? "Scheduled job: " + title : "Scheduled job", body);
        }
        if (head.StartsWith("Reframe watch ", StringComparison.Ordinal))
        {
            var name = head["Reframe watch ".Length..];
            return new InjectedMessage("Scheduled task: " + (name.LastIndexOf(" (", StringComparison.Ordinal) is > 0 and var id ? name[..id] : name), body.Length > 0 ? body : head);
        }
        var said = head.StartsWith("Reframe:", StringComparison.Ordinal) ? head[8..].Trim() : head;
        var line = said.Split('\n')[0];
        return new InjectedMessage("Reframe: " + (line.Length > 90 ? line[..89] + "…" : line), body.Length > 0 ? said + "\n\n" + body : said);
    }

    static string? SenderName(string head, string named)
    {
        if (head.StartsWith("Reframe", StringComparison.Ordinal)) return null;
        var at = head.IndexOf(named, StringComparison.Ordinal);
        if (at < 0) return null;
        var rest = head[(at + named.Length)..];
        const string NoAnswer = "\"; it needs no answer";
        if (rest.EndsWith(NoAnswer, StringComparison.Ordinal) && rest.Length > NoAnswer.Length)
            return rest[..^NoAnswer.Length];
        const string AnswerTo = "; answer it with message_thread to \"";
        const string YouAre = "\"; you are the thread \"";
        for (var pos = rest.LastIndexOf(AnswerTo, StringComparison.Ordinal); pos > 0; pos = rest.LastIndexOf(AnswerTo, pos - 1, StringComparison.Ordinal))
        {
            var after = rest[(pos + AnswerTo.Length)..];
            var tail = after.LastIndexOf(YouAre, StringComparison.Ordinal);
            var repeated = tail > 0 ? after[..tail] : after.EndsWith('"') ? after[..^1] : null;
            if (repeated is { Length: > 0 } && rest.StartsWith(repeated + "\"", StringComparison.Ordinal)
                && (pos == repeated.Length + 1 || rest.AsSpan(repeated.Length).StartsWith("\" on ", StringComparison.Ordinal)))
                return repeated;
        }
        var end = -1;
        foreach (var marker in new[] { "\" on ", "\"; " })
        {
            var idx = rest.IndexOf(marker, StringComparison.Ordinal);
            if (idx > 0 && (end < 0 || idx < end)) end = idx;
        }
        if (end < 0) end = rest.LastIndexOf('"');
        return end > 0 ? rest[..end] : null;
    }

    /// <summary>The text between &lt;name&gt; and &lt;/name&gt;, trimmed, or null.</summary>
    static string? Tag(string text, string name)
    {
        var open = text.IndexOf("<" + name + ">", StringComparison.Ordinal);
        if (open < 0) return null;
        var from = open + name.Length + 2;
        var close = text.IndexOf("</" + name + ">", from, StringComparison.Ordinal);
        return close < 0 ? null : text[from..close].Trim();
    }

    static string? Attribute(string tag, string name)
    {
        var key = name + "=\"";
        var at = tag.IndexOf(key, StringComparison.Ordinal);
        if (at < 0) return null;
        var from = at + key.Length;
        var to = tag.IndexOf('"', from);
        return to < 0 ? null : tag[from..to];
    }
}
