namespace Reframe.Shell.Core;

public enum RunningKind { Shell, Monitor, Agent, Other }

/// <summary>What a thread keeps running beside its conversation, as its client tells it.</summary>
/// <param name="Id">The client's id of the task: the same as long as it runs.</param>
/// <param name="Name">One line: the description the thread gave, else the command without what only launches it.</param>
/// <param name="Command">The whole command, or what an agent was asked; null when the client did not tell it.</param>
/// <param name="Until">When a monitor ends by itself; null when it does not, or that is not known.</param>
/// <param name="OutputPath">The file its output goes to, which may not be there yet or any more.</param>
public sealed record RunningWork(string Id, RunningKind Kind, string Name, string? Command, DateTimeOffset Since, DateTimeOffset? Until, string? OutputPath);
