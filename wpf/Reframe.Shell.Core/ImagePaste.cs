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
/// one is not taken, what was written is taken out again, by the record that the message's typer has of it from the first image to the text (#927).
/// </summary>
/// <param name="typer">The typer of the message that the images belong to.</param>
/// <param name="output">Ends when the session writes something, or after a moment.</param>
/// <param name="stop">Why nothing more may be written now, or null: asked right before each image, after the last look (<see cref="SendCheck"/>).</param>
/// <param name="ready">Whether the message may still go in now that so many images are there (<see cref="PromptTyper.ReadyAsync"/>): null, or why not.</param>
public sealed class ImagePaste(PromptTyper typer, Func<Task> output, Func<string?> stop, Func<int, Task<string?>> ready)
{
    const string Changed = "The session's prompt changed while the images were added.";

    /// <summary>How long one image may take, and how long other text than a mark has to stand to count as the answer.</summary>
    public TimeSpan Patience { get; init; } = TimeSpan.FromSeconds(45);
    public TimeSpan Settled { get; init; } = TimeSpan.FromSeconds(2);

    /// <summary>Why the images are not all in, or null when they are. <paramref name="Left"/>: something written may still stand in the prompt.</summary>
    public readonly record struct Outcome(string? Error, bool Left = false);

    // The client has not answered the last image yet: a large one takes seconds, and the prompt looks as before until its mark is there.
    bool open;

    /// <param name="images">Each image's name, for what is said of it, and its path as it is typed.</param>
    public async Task<Outcome> PutInAsync(IReadOnlyList<(string Name, string Typed)> images)
    {
        if (stop() is { } early) return new(early);
        if (await typer.SeeAsync() is not { At: Standing.Prompt, Text.Length: 0, Stashed: false })
            return new("The session's prompt could not be seen empty, and images are only put in an empty one. Look in its terminal, then try again.");
        for (var n = 0; n < images.Count; n++)
        {
            // The one before was seen: something can have come up since (#928).
            if (n > 0 && !await typer.HoldsAsync(new SentText("", n))) return await UndoAsync(Changed, n);
            if (stop() is { } why) return await UndoAsync(why, n);
            open = true;
            await typer.AddImageAsync(images[n].Typed, n);
            if (await TakenAsync(n + 1) is { } not) return await UndoAsync(not.Length > 0 ? not : $"{images[n].Name} was not taken as an image by the session.", n + 1);
            // The limit can be reached meanwhile (#941).
            if (await ready(n + 1) is { } no) return await UndoAsync(no, n + 1);
        }
        return default;
    }

    /// <summary>Null once the prompt holds so many images and nothing else; "" when this one did not become one; else what stopped it.</summary>
    async Task<string?> TakenAsync(int count)
    {
        var last = DateTime.UtcNow + Patience;
        (string Text, DateTime Since) other = ("", default);
        while (DateTime.UtcNow < last)
        {
            if (stop() is { } why) return why;
            var next = output();
            var now = await typer.SeeAsync();
            if (typer.HasImages(count))
            {
                open = false;
                return null;
            }
            if (typer.Lost) return Changed;
            if (now is { At: Standing.LimitMenu })
            {
                var no = await ready(count);
                open = !typer.HasImages(count);
                return no;
            }
            if (now is { At: Standing.Prompt, Text: var text })
            {
                if (!ImageMarks.In(text).Other) other = ("", default);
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

    async Task<Outcome> UndoAsync(string error, int written)
    {
        if (written == 0) return new(error);
        // Its mark can have come since the last look.
        await typer.SeeAsync();
        if (typer.HasImages(written)) open = false;
        return new(error, !await typer.TakeImagesOutAsync() || open);
    }
}
