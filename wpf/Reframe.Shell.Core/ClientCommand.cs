namespace Reframe.Shell.Core;

/// <summary>What Claude Code writes into the transcript for a command typed at its prompt: a slash command, a shell command
/// ("!"), or what either printed.</summary>
public sealed record ClientCommand(ClientCommand.What Kind, string Text)
{
    public enum What { Typed, Printed, Note }

    /// <summary>Null when the text is no command's record.</summary>
    public static ClientCommand? Parse(string text)
    {
        var t = text.TrimStart();
        if (t.Length == 0 || t[0] != '<' || PastedText.Split(t) is [{ IsPasted: true }, ..]) return null;
        if (Tag(t, "command-name") is { } name)
            return new ClientCommand(What.Typed, ((name.StartsWith('/') ? name : "/" + name) + " " + PastedText.Plain(Tag(t, "command-args") ?? "")).Trim());
        if (Tag(t, "bash-input") is { } shell) return new ClientCommand(What.Typed, "! " + PastedText.Plain(shell));
        if (t.StartsWith("<local-command-caveat>", StringComparison.Ordinal)) return new ClientCommand(What.Note, "");
        if (t.StartsWith("<local-command-std", StringComparison.Ordinal) || t.StartsWith("<bash-std", StringComparison.Ordinal))
            return new ClientCommand(What.Printed, Plain(string.Join("\n",
                new[] { "local-command-stdout", "local-command-stderr", "bash-stdout", "bash-stderr" }.Select(n => Tag(t, n)).Where(s => s is { Length: > 0 }))));
        return null;
    }

    static string? Tag(string text, string name)
    {
        var open = text.IndexOf("<" + name + ">", StringComparison.Ordinal);
        if (open < 0) return null;
        var from = open + name.Length + 2;
        var close = text.IndexOf("</" + name + ">", from, StringComparison.Ordinal);
        return (close < 0 ? text[from..] : text[from..close]).Trim();
    }

    /// <summary>The text without a terminal's colour codes.</summary>
    static string Plain(string text) => text.Contains('\u001b') ? System.Text.RegularExpressions.Regex.Replace(text, "\u001b\\[[0-9;?]*[ -/]*[@-~]", "") : text;
}
