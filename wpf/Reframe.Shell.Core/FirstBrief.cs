namespace Reframe.Shell.Core;

/// <summary>A new Gemini thread's first prompt on its way: first a short starting turn, then the prompt itself.</summary>
/// <param name="text">Null for a thread opened without a prompt: only the starting message goes in.</param>
public sealed class FirstBrief(string? text)
{
    readonly TaskCompletionSource<bool> given = new(TaskCreationOptions.RunContinuationsAsynchronously);

    public string? Text { get; } = text;
    public bool Started, SeenBusy;

    /// <summary>Being typed in: other messages still wait for it.</summary>
    public bool Giving;

    /// <summary>What is being typed in, once it is written: kept as unsure if Reframe stops now.</summary>
    public UnsureDelivery? Typed;

    /// <summary>The prompt's typing ended. <paramref name="sent"/>: it got its Enter; else it waits in the thread's queue.</summary>
    public void Ended(bool sent) => given.TrySetResult(sent);

    /// <summary>After a refusal: whether the thread has to be told to go on. A refused starting turn has nothing to go on with, as its prompt
    /// still comes. When the prompt is being typed in, its outcome decides: sent, it was refused itself; not sent, it waits (#930).</summary>
    public Task<bool> NeedsGoOnAsync() => Giving ? given.Task : Task.FromResult(false);
}
