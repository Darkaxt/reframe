using System.Globalization;

namespace Reframe.Shell.Core;

/// <summary>One turn of the conversation: your message, the steps the agent took, and its answer.</summary>
public sealed class ChatTurn
{
    public string Key { get; internal set; } = "";
    public UserMessageItem? Ask { get; init; }
    /// <summary>What it did, in order: thoughts, tool calls and the prose between them.</summary>
    public List<ChatItem> Steps { get; } = [];
    /// <summary>The prose no step follows.</summary>
    public List<AssistantTextItem> Answer { get; } = [];
    /// <summary>What the client noted after the answer (a compaction).</summary>
    public List<ChatItem> After { get; } = [];
    public bool Interrupted { get; internal set; }
    /// <summary>Your next message went into the running turn, so this one had no end of its own.</summary>
    public bool WentOn { get; internal set; }

    public IEnumerable<ToolCallItem> Calls
    {
        get
        {
            foreach (var step in Steps)
                if (step is ToolGroupItem group)
                    foreach (var call in group.Calls) yield return call;
                else if (step is ToolCallItem single) yield return single;
        }
    }
}

public static class ChatTurns
{
    /// <summary>Whether the row is for reading: the transcript also holds the client's bookkeeping.</summary>
    static bool Shown(ChatItem item) => item switch
    {
        UnknownItem or SystemNoticeItem { Bare: true } => false,
        UserMessageItem user => !user.Text.StartsWith("[Image: source:", StringComparison.Ordinal)
            && ClientCommand.Parse(user.Text) is not { Kind: ClientCommand.What.Note } and not { Kind: ClientCommand.What.Printed, Text: "" },
        _ => true,
    };

    static bool Together(UserMessageItem one, UserMessageItem next) =>
        DateTimeOffset.TryParse(one.Timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var from)
        && DateTimeOffset.TryParse(next.Timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var to) && (to - from).Duration() < TimeSpan.FromSeconds(1);

    public static List<ChatTurn> Build(IEnumerable<ChatItem> items)
    {
        var turns = new List<ChatTurn>();
        var rest = new List<ChatItem>();
        void End()
        {
            if (turns.Count > 0) Divide(turns[^1], rest);
            rest.Clear();
        }
        foreach (var item in items)
        {
            if (!Shown(item)) continue;
            if (item is UserMessageItem { Interrupts: true })
            {
                if (turns.Count > 0) turns[^1].Interrupted = true;
                continue;
            }
            // A background task's notice, and what a command printed, belong to the turn they came in.
            var note = item is UserMessageItem said && turns.Count > 0
                && (said.MidTurn && InjectedMessage.Parse(said.Text) is { Body: "" } || ClientCommand.Parse(said.Text) is { Kind: ClientCommand.What.Printed });
            if (item is UserMessageItem user && !note)
            {
                // Two at once are one submission: the client took them together.
                if (turns.Count > 0) turns[^1].WentOn = user.MidTurn || rest.Count == 0 && turns[^1].Ask is { } asked && Together(asked, user);
                End();
                turns.Add(new ChatTurn { Key = user.Key, Ask = user });
                continue;
            }
            if (turns.Count == 0) turns.Add(new ChatTurn { Key = "start:" + item.Key });
            rest.Add(item);
        }
        End();
        return turns;
    }

    static void Divide(ChatTurn turn, List<ChatItem> rest)
    {
        var step = rest.FindLastIndex(i => i is ToolGroupItem or ToolCallItem or ThinkingItem or UserMessageItem { MidTurn: true } or AssistantTextItem { Error: not null });
        for (var n = 0; n < rest.Count; n++)
        {
            // Of the client's attempts at one request only the last failure says something.
            if (rest[n] is AssistantTextItem { Error: "agy" } && n + 1 < rest.Count && rest[n + 1] is AssistantTextItem { Error: "agy" }) continue;
            if (n > step && rest[n] is AssistantTextItem prose && turn.After.Count == 0) turn.Answer.Add(prose);
            else if (n > step && turn.Answer.Count > 0) turn.After.Add(rest[n]);
            else turn.Steps.Add(rest[n]);
        }
    }
}
