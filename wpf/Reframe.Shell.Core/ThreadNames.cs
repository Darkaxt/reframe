using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Which threads a name given to a thread tool means. The host checks a message's delivery for the same ones
/// (reframe-host's delivery.rs, <c>reached</c>): change both.</summary>
public static partial class ThreadNames
{
    [GeneratedRegex(@"^(.*\S)\s*\[([0-9a-fA-F]{4,})\]$")]
    private static partial Regex WithId();

    /// <summary>The threads other than the asker's that carry the name: a thread's own name (given here or by Claude)
    /// wins over the folder name a nameless thread is shown by.</summary>
    public static List<SessionRecord> Find(string askerId, string name, IEnumerable<SessionRecord> sessions)
    {
        var others = sessions.Where(r => r.Id != askerId).ToList();
        // A thread's id or its conversation's (list_threads' id and conversationId) is that thread.
        if (Guid.TryParse(name, out _) && others.Where(r => string.Equals(r.Id, name, StringComparison.OrdinalIgnoreCase)
                || string.Equals(r.ClaudeSessionId, name, StringComparison.OrdinalIgnoreCase)).ToList() is { Count: > 0 } byId)
            return byId;
        // "name [0e0e25]": the id suffix the thread list shows picks one of several threads of the same name.
        var suffix = WithId().Match(name);
        if (suffix.Success)
        {
            var prefix = suffix.Groups[2].Value;
            var named = Find(askerId, suffix.Groups[1].Value, others).Where(r => r.Id.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)
                || r.ClaudeSessionId.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)).ToList();
            if (named.Count > 0) return named;
        }
        var matches = others.Where(r => string.Equals((string.IsNullOrWhiteSpace(r.Name) ? r.ClaudeName : r.Name)?.Trim(), name, StringComparison.OrdinalIgnoreCase)).ToList();
        if (matches.Count == 0)
            matches = others.Where(r => string.Equals(StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd).Trim(), name, StringComparison.OrdinalIgnoreCase)).ToList();
        return matches;
    }
}
