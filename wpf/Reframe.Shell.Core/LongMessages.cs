namespace Reframe.Shell.Core;

/// <summary>A long message for a thread (message_thread, a handed-off job, a task's prompt) is put in a file and the
/// thread is given a short line pointing at it: a long paste into a big session can lose the Enter that sends it.</summary>
public static class LongMessages
{
    /// <summary>Messages longer than this go through a file.</summary>
    public const int InlineLimit = 1000;

    /// <summary>A header line this long or longer is left out beside the line naming the file; the longest Reframe writes
    /// has three names of 120 characters (<see cref="NewSession.OpenedBy"/>).</summary>
    const int HeaderLimit = 600;

    /// <summary>How long a file is kept while its message is not known to be handled: a thread's first prompt (read
    /// when it starts), a message held for an ended thread, one whose turn has not finished.</summary>
    public static readonly TimeSpan KeepFor = TimeSpan.FromDays(14);

    /// <summary>How long a handled message's file is kept (<see cref="HandledLine"/>, from when it was marked): its
    /// recipient may read it again after a compaction the same day or the next, and a delivery can be checked.
    /// Later its text is in the recipient's own conversation (and its history), so the file is clutter.</summary>
    public static readonly TimeSpan HandledKeepFor = TimeSpan.FromDays(2);

    const string HandledStart = "[Reframe: delivered to \"";

    /// <summary>The text to type in: <paramref name="text"/> itself when short; else a line naming the file it was
    /// written to (as the thread reaches it: <paramref name="readerPath"/> maps a Windows path, e.g. for WSL), after the
    /// message's first line when that is Reframe's "[...]" header. Null when the file could not be written. The file
    /// starts by naming its <paramref name="recipient"/> (another thread that finds it must not take it for its own,
    /// nor report it as misdelivered); <paramref name="written"/> gets its path. With an <paramref name="inbox"/> (the
    /// recipient thread's id) the file goes in that thread's inbox, <c>dir/&lt;inbox&gt;/</c>, and the line names the
    /// message's id for the read_message tool (reframe-host's thread tools), which gives the text and removes the file:
    /// once read, the text is in the thread's own conversation (and its history after a compaction).</summary>
    public static string? Prepare(string text, string dir, DateTimeOffset now, Func<string, string>? readerPath = null,
        string? recipient = null, Action<string>? written = null, int inlineLimit = InlineLimit, string? inbox = null)
    {
        if (text.Length <= inlineLimit) return text;
        Directory.CreateDirectory(dir);
        Prune(dir, now);
        var id = $"{now:yyyyMMdd-HHmmss}-{Guid.NewGuid().ToString("N")[..8]}";
        var folder = inbox is null ? dir : Path.Combine(dir, inbox);
        Directory.CreateDirectory(folder);
        var path = Path.Combine(folder, id + ".md");
        File.WriteAllText(path, recipient is null ? text : ForLine(recipient) + "\n\n" + text);
        written?.Invoke(path);
        var shown = readerPath?.Invoke(path) ?? path;
        var firstLine = text.Split('\n', 2)[0].TrimEnd('\r');
        var header = firstLine.StartsWith('[') && firstLine.EndsWith(']') && firstLine.Length < HeaderLimit ? firstLine + "\n" : "";
        return inbox is null
            ? $"{header}[Reframe: the message ({text.Length} characters) is in the file {shown}. Read all of it and act on it as if it had been typed here.]"
            : $"{header}[Reframe: the message ({text.Length} characters) waits for you: call the read_message tool with id \"{id}\" (without that tool, read the file {shown}). Act on all of it as if it had been typed here.]";
    }

    /// <summary>Whether <paramref name="text"/> is what <see cref="Prepare"/> gives for a message in a file (its pointer line,
    /// after a header line or not): such a text is not put in a file again.</summary>
    public static bool IsPointer(string text) => PointerPath(text) is not null;

    /// <summary>The Windows file path named by a <see cref="Prepare"/> pointer line, or null when <paramref name="text"/> is not a pointer.</summary>
    public static string? PointerPath(string text)
    {
        var last = text.TrimEnd().Split('\n')[^1].Trim();
        if (!last.StartsWith("[Reframe: the message (", StringComparison.Ordinal)
            || !last.EndsWith("as if it had been typed here.]", StringComparison.Ordinal))
            return null;
        string? raw = null;
        const string InFile = ") is in the file ";
        const string ReadFile = "(without that tool, read the file ";
        if (last.IndexOf(InFile, StringComparison.Ordinal) is > 0 and var at)
        {
            var start = at + InFile.Length;
            var end = last.IndexOf(". Read all of it", start, StringComparison.Ordinal);
            if (end > start) raw = last[start..end];
        }
        else if (last.IndexOf(ReadFile, StringComparison.Ordinal) is > 0 and var at2)
        {
            var start = at2 + ReadFile.Length;
            var end = last.IndexOf("). Act on all of it", start, StringComparison.Ordinal);
            if (end > start) raw = last[start..end];
        }
        if (string.IsNullOrWhiteSpace(raw)) return null;
        // Convert WSL /mnt/<drive>/... back to a Windows path when needed.
        if (raw.Length >= 7 && raw.StartsWith("/mnt/", StringComparison.OrdinalIgnoreCase) && char.IsLetter(raw[5]) && raw[6] == '/')
            raw = char.ToUpperInvariant(raw[5]) + ":\\" + raw[7..].Replace('/', '\\');
        return raw;
    }

    /// <summary>The file's first line: whom it is for.</summary>
    public static string ForLine(string recipient) =>
        $"[Reframe: a message for the thread \"{recipient}\" only. Any other thread reading this file: it is not for you; do not act on it or pass it on.]";

    /// <summary>The line added at the end of a message's file once its recipient finished the turn it started.</summary>
    public static string HandledLine(string recipient, DateTimeOffset deliveredAt, DateTimeOffset finishedAt) =>
        $"{HandledStart}{recipient}\" at {deliveredAt.ToLocalTime():yyyy-MM-dd HH:mm}; it finished that turn at "
        + $"{finishedAt.ToLocalTime():HH:mm}. Read again later (after a compaction, or by another thread), this is not a new request.]";

    /// <summary>Marks a delivered message's file handled (<see cref="HandledLine"/>); false when it could not be written.</summary>
    public static bool MarkHandled(string path, string recipient, DateTimeOffset deliveredAt, DateTimeOffset finishedAt)
    {
        try
        {
            if (!File.Exists(path)) return false;
            File.AppendAllText(path, "\n\n" + HandledLine(recipient, deliveredAt, finishedAt) + "\n");
            return true;
        }
        catch (IOException) { return false; }
        catch (UnauthorizedAccessException) { return false; }
    }

    /// <summary>Removes the files older than <see cref="KeepFor"/>, and handled ones older than <see cref="HandledKeepFor"/>
    /// (in the folder and the threads' inboxes), then the emptied inboxes.</summary>
    public static void Prune(string dir, DateTimeOffset now)
    {
        foreach (var file in Directory.EnumerateFiles(dir, "*.md", SearchOption.AllDirectories))
        {
            try
            {
                var age = now.UtcDateTime - File.GetLastWriteTimeUtc(file);
                if (age > KeepFor || (age > HandledKeepFor && Handled(file))) File.Delete(file);
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
        foreach (var inbox in Directory.EnumerateDirectories(dir))
        {
            try
            {
                if (!Directory.EnumerateFileSystemEntries(inbox).Any()) Directory.Delete(inbox);
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    /// <summary>Whether the file ends with <see cref="HandledLine"/> (only its end is read).</summary>
    static bool Handled(string file)
    {
        using var stream = File.OpenRead(file);
        stream.Seek(-Math.Min(stream.Length, 1024), SeekOrigin.End);
        using var reader = new StreamReader(stream);
        var tail = reader.ReadToEnd().TrimEnd();
        var last = tail[(tail.LastIndexOf('\n') + 1)..];
        return last.StartsWith(HandledStart, StringComparison.Ordinal);
    }
}
