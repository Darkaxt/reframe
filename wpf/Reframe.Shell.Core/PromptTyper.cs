namespace Reframe.Shell.Core;

/// <summary>
/// Types into a thread's prompt and nowhere else: before a text the client has to stand at its prompt, and before every Enter the
/// text has to stand in it. A menu that takes the keys (a limit, a question, a dialog) gets neither.
/// </summary>
/// <param name="write">Writes into the session.</param>
/// <param name="look">The session's screen as it is now; null when it cannot be read.</param>
/// <param name="output">Ends when the session writes something, or after a moment.</param>
public sealed class PromptTyper(Func<string, Task> write, Func<Task<(string Data, int Rows)?>> look, Func<Task> output, bool gemini)
{
    const string Escape = "\u001b", ClearLine = "\u0015";

    /// <summary>How long a text may take to stand in the prompt: a long one into a big session is read in slowly.</summary>
    public TimeSpan Patience { get; init; } = TimeSpan.FromSeconds(15);

    /// <summary>How long something else than the prompt has to stand there: the screen can be in the middle of being drawn.</summary>
    public TimeSpan Settles { get; init; } = TimeSpan.FromSeconds(1.5);

    /// <summary>How long a menu may take to close before Esc is pressed a second and last time.</summary>
    public TimeSpan Closing { get; init; } = TimeSpan.FromSeconds(3);

    string before = "";

    async Task<ClientScreen.Look?> LookAsync() => await look() is var (data, rows) ? ClientScreen.Of(data, rows, gemini) : null;

    /// <summary>Null when the client stands at its prompt; else what is there instead. The menu after a limit is closed with Esc, which
    /// chooses nothing; every other one is left to the user.</summary>
    public async Task<string?> ReadyAsync()
    {
        DateTime? other = null, pressed = null;
        for (var presses = 0; ;)
        {
            var next = output();
            var now = await LookAsync();
            if (now is { At: Standing.Prompt } prompt)
            {
                before = prompt.Text;
                return null;
            }
            if (now is { At: Standing.LimitMenu })
            {
                other = null;
                if (pressed is null || DateTime.UtcNow - pressed > Closing)
                {
                    if (presses++ == 2) return "its client shows the menu of a reached limit, which did not close";
                    pressed = DateTime.UtcNow;
                    await write(Escape);
                }
            }
            else if (DateTime.UtcNow - (other ??= DateTime.UtcNow) >= Settles)
                return now is null ? "its screen could not be read" : "its client shows a menu, a question or something else than its prompt";
            await next;
        }
    }

    /// <summary>Whether the text stands in the prompt now.</summary>
    public async Task<bool> HoldsAsync(string text) => (await HeldAsync(text)).Holds;

    async Task<(bool Holds, bool Menu)> HeldAsync(string text)
    {
        if (await look() is not var (data, rows)) return default;
        var now = ClientScreen.Of(data, rows, gemini, text.StartsWith('/'));
        return (now.At == Standing.Prompt ? now.Text.Length > 0 && now.Text != before : now.At == Standing.Other && ClientScreen.EndsWith(data, rows, text), now.At == Standing.LimitMenu);
    }

    /// <summary>Waits until the text stands in the prompt; false when it does not, or a menu came up instead.</summary>
    public async Task<bool> SeenAsync(string text)
    {
        for (var last = DateTime.UtcNow + Patience; ;)
        {
            var next = output();
            var (holds, menu) = await HeldAsync(text);
            if (holds || menu || DateTime.UtcNow > last) return holds;
            await next;
        }
    }

    /// <summary>Takes out what was typed and not sent. True when the prompt is seen as it was before.</summary>
    public async Task<bool> TakeOutAsync()
    {
        if (await ReadyAgainAsync() is not { } text) return false;
        for (var tries = 0; tries < 60 && text != before; tries++)
        {
            var next = output();
            await write(ClearLine);
            await next;
            // Something came up over the prompt: no more keys.
            if (await LookAsync() is not { At: Standing.Prompt } now) return false;
            // Another client's key: it does nothing there.
            if (tries == 3 && now.Text == text) return false;
            text = now.Text;
        }
        return text == before;
    }

    async Task<string?> ReadyAgainAsync()
    {
        var was = before;
        var there = await ReadyAsync() is null;
        var text = before;
        before = was;
        return there ? text : null;
    }
}
