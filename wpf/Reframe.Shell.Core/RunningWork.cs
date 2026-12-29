using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

public enum RunningKind { Shell, Monitor, Agent, Other }

/// <summary>What a thread keeps running beside its conversation, as its client tells it.</summary>
/// <param name="Id">The client's id of the task: the same as long as it runs.</param>
/// <param name="Name">One line: the description the thread gave, else the command without what only launches it.</param>
/// <param name="Command">The whole command, or what an agent was asked; null when the client did not tell it.</param>
/// <param name="Until">When a monitor ends by itself; null when it does not, or that is not known.</param>
/// <param name="OutputPath">The file its output goes to, which may not be there yet or any more.</param>
public sealed record RunningWork(string Id, RunningKind Kind, string Name, string? Command, DateTimeOffset Since, DateTimeOffset? Until, string? OutputPath)
{
    /// <summary>A thread's list as the host gives it (<c>running.list</c>, <c>running.changed</c>); null for anything else.</summary>
    public static (string SessionId, IReadOnlyList<RunningWork> Work)? Parse(JsonNode? node)
    {
        if (node is not JsonObject told || Text(told["sessionId"]) is not { } id || told["work"] is not JsonArray list) return null;
        return (id, list.Select(One).OfType<RunningWork>().ToList());
    }

    static RunningWork? One(JsonNode? node)
    {
        if (node is not JsonObject work || Text(work["id"]) is not { } id || Time(work["since"]) is not { } since) return null;
        var kind = Text(work["kind"]) switch { "shell" => RunningKind.Shell, "monitor" => RunningKind.Monitor, "agent" => RunningKind.Agent, _ => RunningKind.Other };
        var command = Text(work["command"]);
        return new(id, kind, RunningName.Of(kind, Text(work["description"]), command), command, since, Time(work["until"]), Text(work["output"]));
    }

    /// <summary>All of it in the few words a header or row has: the oldest one's name, and how many more.</summary>
    public static string Label(IReadOnlyList<RunningWork> work) =>
        BackgroundWork.Truncate(work[0].Name) + (work.Count > 1 ? $" (+{work.Count - 1} more)" : "");

    static string? Text(JsonNode? node) => node is JsonValue value && value.TryGetValue<string>(out var text) && !string.IsNullOrWhiteSpace(text) ? text : null;

    static DateTimeOffset? Time(JsonNode? node) =>
        node is JsonValue value && value.TryGetValue<long>(out var ms) && ms is > 0 and < 253_402_300_800_000 ? DateTimeOffset.FromUnixTimeMilliseconds(ms) : null;
}
