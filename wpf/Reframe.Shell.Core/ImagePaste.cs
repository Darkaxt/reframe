namespace Reframe.Shell.Core;

/// <summary>An image file for a message: Claude Code makes an image of a pasted path that names one of these.</summary>
public static class ImageFile
{
    static readonly HashSet<string> Endings = new(StringComparer.OrdinalIgnoreCase) { ".png", ".jpg", ".jpeg", ".gif", ".webp" };

    public static bool Is(string path) => Endings.Contains(Path.GetExtension(path));

    /// <summary>Why the file cannot go as an image, or null: it is looked into, as the client would only write its path.</summary>
    public static string? Refusal(string path)
    {
        try
        {
            using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            Span<byte> start = stackalloc byte[12];
            start = start[..file.ReadAtLeast(start, start.Length, throwOnEndOfStream: false)];
            return Begins(start) ? null : "is not a picture that Claude Code can read";
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
            return "is not there any more";
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
        {
            return "could not be read: " + e.Message;
        }
    }

    static bool Begins(ReadOnlySpan<byte> start) =>
        start.StartsWith((ReadOnlySpan<byte>)[0x89, (byte)'P', (byte)'N', (byte)'G']) || start.StartsWith((ReadOnlySpan<byte>)[0xFF, 0xD8, 0xFF]) || start.StartsWith("GIF8"u8)
        || start.Length == 12 && start.StartsWith("RIFF"u8) && start[8..].SequenceEqual("WEBP"u8);
}

/// <summary>
/// Puts images into a session's empty prompt, each as a paste of its own, and makes sure of each on the thread's screen: Claude
/// Code writes "[Image #n]" for one it took, and leaves the path standing for one it did not. Nothing is sent from here. When
/// one is not taken, what was written is taken out again; the prompt was seen empty before, so none of that is the user's (their
/// keys wait meanwhile, <see cref="InputGuard"/>).
/// </summary>
/// <param name="write">Writes into the session.</param>
/// <param name="look">The session's screen as it is now; null when it cannot be read.</param>
/// <param name="output">Ends when the session writes something, or after a moment.</param>
/// <param name="stop">Why nothing more may be written now, or null: asked right before each image, after the last look (<see cref="SendCheck"/>).</param>
/// <param name="ready">Whether the message may still go in now that so many images are there (<see cref="PromptTyper.ReadyAsync"/>): null, or why not.</param>
public sealed class ImagePaste(Func<string, Task> write, Func<Task<(string Data, int Rows)?>> look, Func<Task> output, Func<string?> stop, Func<int, Task<string?>> ready)
{
    /// <summary>How long one image may take, and how long other text than a mark has to stand to count as the answer.</summary>
    public TimeSpan Patience { get; init; } = TimeSpan.FromSeconds(45);
    public TimeSpan Settled { get; init; } = TimeSpan.FromSeconds(2);

    /// <summary>Why the images are not all in, or null when they are. <paramref name="Left"/>: something written may still stand in the prompt.</summary>
    public readonly record struct Outcome(string? Error, bool Left = false);

    // The client has not answered the last image yet: a large one takes seconds, and the prompt looks empty until its mark is there.
    bool open;

    const string ClearLine = "\u0015";

    /// <param name="images">Each image's name, for what is said of it, and its path as it is typed.</param>
    public async Task<Outcome> PutInAsync(IReadOnlyList<(string Name, string Typed)> images)
    {
        if (stop() is { } early) return new(early);
        if (!await EmptyAsync()) return new("The session's prompt could not be seen empty, and images are only put in an empty one. Look in its terminal, then try again.");
        for (var n = 0; n < images.Count; n++)
        {
            // The one before was seen: something can have come up since (#928).
            var before = n > 0 ? await LookAsync() : null;
            if (n > 0 && (before is not { } now || !new SentText("", n).StandsIn(now)))
            {
                const string Changed = "The session's prompt changed while the images were added.";
                // Seen without them, what stands there later is not known to be Reframe's (#927).
                return before is { At: Standing.Prompt or Standing.Cropped } ? new Outcome(Changed, Left: before is not { At: Standing.Prompt, Text.Length: 0 }) : await UndoAsync(Changed, images, n);
            }
            if (stop() is { } why) return await UndoAsync(why, images, n);
            open = true;
            await write(PasteText.Prepare(images[n].Typed, true));
            if (await TakenAsync(n + 1) is { } not) return await UndoAsync(not.Length > 0 ? not : $"{images[n].Name} was not taken as an image by the session.", images, n + 1);
            // The limit can be reached meanwhile (#941).
            if (await ready(n + 1) is { } no) return await UndoAsync(no, images, n + 1);
        }
        return default;
    }

    async Task<ClientScreen.Look?> LookAsync() => await look() is var (data, rows) ? ClientScreen.Of(data, rows) : null;

    async Task<bool> EmptyAsync() => await LookAsync() is { At: Standing.Prompt, Text.Length: 0, Stashed: false };

    /// <summary>Null once the prompt holds so many images and nothing else; "" when this one did not become one; else what stopped it.</summary>
    async Task<string?> TakenAsync(int count)
    {
        var last = DateTime.UtcNow + Patience;
        (string Text, DateTime Since) other = ("", default);
        while (DateTime.UtcNow < last)
        {
            if (stop() is { } why) return why;
            var next = output();
            var now = await LookAsync();
            if (now is { At: Standing.LimitMenu })
            {
                if (await ready(count) is { } no) return no;
                open = false;
                return null;
            }
            if (now is { At: Standing.Prompt, Text: var text })
            {
                var (marks, more) = ImageMarks.In(text);
                if (marks == count && !more)
                {
                    open = false;
                    return null;
                }
                if (!more) other = ("", default);
                else if (other.Text != text) other = (text, DateTime.UtcNow);
                else if (DateTime.UtcNow - other.Since > Settled)
                {
                    open = false;
                    return "";
                }
            }
            await next;
        }
        return "";
    }

    /// <summary>Takes out what was written, and nothing else: Ctrl+U empties the cursor's row, and once more joins it to the one before. What was
    /// not answered may still come.</summary>
    async Task<Outcome> UndoAsync(string error, IReadOnlyList<(string Name, string Typed)> images, int written)
    {
        if (written == 0) return new(error);
        // What can stand there of it: the marks of the images so far, or behind them the path of one that was not taken. It is begun only on all of
        // one of these, and gone on with on what is left of it (#927).
        SentText[] ours = [.. Enumerable.Range(1, written).Select(n => new SentText("", n)), .. Enumerable.Range(0, written).Select(n => new SentText(images[n].Typed, n))];
        var begun = false;
        for (var tries = 0; tries < 8 + 2 * written; tries++)
        {
            // A question on the screen would get the key; a text that is not ours stays.
            if (await LookAsync() is not { At: Standing.Prompt } now) break;
            if (now.Text.Length == 0) return new(error, open);
            if (!ours.Any(o => o.StandsIn(now) || begun && o.RestIn(now))) break;
            begun = true;
            var next = output();
            await write(ClearLine);
            await next;
        }
        return new(error, open || !await EmptyAsync());
    }
}
