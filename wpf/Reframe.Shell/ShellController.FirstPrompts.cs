using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A new Gemini thread's first prompt. agy takes a prompt given on its command line before its MCP servers are
/// up, and that turn runs without Reframe's thread tools (a subthread then cannot report with message_thread). So the
/// prompt is kept out of the spawn (SpawnPlans.Input) and typed in when the thread's tools server says agy listed its
/// tools, or after <see cref="ToolsWait"/> when it never says so (an older host's tools server).</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ToolsWait = TimeSpan.FromSeconds(30);

    /// <summary>Session id → the first prompt it waits to be given.</summary>
    readonly Dictionary<string, string> firstPrompts = [];

    void AwaitToolsForFirstPrompt(SessionRecord record, string mode)
    {
        if (record.Launch.Provider != "gemini" || mode != "new" || record.Used == true
            || record.Launch.InitialPrompt is not { Length: > 0 } prompt) return;
        firstPrompts[record.Id] = prompt;
        _ = GiveFirstPromptLaterAsync(record.Id, prompt);
    }

    async Task GiveFirstPromptLaterAsync(string sessionId, string prompt)
    {
        await Task.Delay(ToolsWait);
        if (!firstPrompts.TryGetValue(sessionId, out var waiting) || !ReferenceEquals(waiting, prompt)) return;
        TaskLog($"first prompt: {sessionId} did not say its tools are listed in {ToolsWait.TotalSeconds:0} s; typed in now");
        await GiveFirstPromptAsync(sessionId);
    }

    async Task ToolsReadyAsync(string? sessionId)
    {
        if (sessionId is null || !firstPrompts.ContainsKey(sessionId)) return;
        TaskLog($"first prompt: {sessionId} has its tools; typed in now");
        await GiveFirstPromptAsync(sessionId);
    }

    async Task GiveFirstPromptAsync(string sessionId)
    {
        if (!firstPrompts.Remove(sessionId, out var prompt) || !State.Sessions.TryGetValue(sessionId, out var record)) return;
        // A long one through a file, as a long message to a thread.
        if (!await TypeIntoAsync(sessionId, ThroughFile(record, prompt))) TaskLog($"first prompt: {sessionId} could not be given its first prompt");
    }
}
