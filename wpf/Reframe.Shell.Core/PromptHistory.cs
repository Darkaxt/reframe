using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>
/// Keeps Reframe's own messages out of Claude Code's prompt history (<c>history.jsonl</c> in its home), which the prompt's
/// up and down arrows walk through. Reframe types its messages (a thread's report, a task's run, a wake, a warning) into
/// the prompt as the user would, so Claude Code records them as the user's prompts, and an arrow brings an old one back
/// as if it were new. Those entries are taken out: every line whose prompt starts with one of Reframe's headers
/// (<see cref="IsReframes"/>). Every other line is kept byte for byte. The file is replaced only when it did not change
/// while it was read (a Claude Code that appends meanwhile makes it try again later).
/// </summary>
public static class PromptHistory
{
    public const string FileName = "history.jsonl";

    static readonly string[] Headers =
    [
        "[Reframe", "[message from the Reframe thread", "[opened by the Reframe thread", "[opened by a Reframe thread",
        "[woken by the Reframe thread",
    ];

    /// <summary>A prompt that is nothing but Claude Code's placeholder for one long paste.</summary>
    static readonly System.Text.RegularExpressions.Regex Pasted = new(@"^\[Pasted text #\d+( \+\d+ lines)?\]$");

    /// <summary>Whether a prompt is one of Reframe's own messages (unwraps a single outer pasted block once).</summary>
    public static bool IsReframes(string? prompt) =>
        prompt is not null && IsReframesUnwrapped(PastedText.UnwrapSingle(prompt));

    /// <summary>Whether already-unwrapped text begins with one of Reframe's own headers.</summary>
    public static bool IsReframesUnwrapped(string? prompt)
    {
        if (prompt is null) return false;
        var trimmed = prompt.TrimStart();
        return Headers.Any(h => trimmed.StartsWith(h, StringComparison.Ordinal));
    }

    /// <summary>Takes Reframe's messages out of <paramref name="file"/>; how many were taken out (0 when the file is missing,
    /// has none, is locked by Claude Code or changed meanwhile: the next prune tries again). Claude Code writes the file
    /// under a lock directory beside it (<c>history.jsonl.lock</c>, proper-lockfile's); the prune takes the same lock.</summary>
    public static int Prune(string file)
    {
        var info = new FileInfo(file);
        if (!info.Exists) return 0;
        var lockDir = file + ".lock";
        if (!CreateDirectory(lockDir, IntPtr.Zero)) return 0;
        var temp = file + ".reframe";
        try
        {
            var (length, written) = (info.Length, info.LastWriteTimeUtc);
            var removed = 0;
            using (var input = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 16))
            using (var output = new FileStream(temp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 16))
            {
                foreach (var line in Lines(input))
                {
                    if (Reframes(line)) removed++;
                    else output.Write(line);
                }
            }
            info.Refresh();
            if (removed == 0 || info.Length != length || info.LastWriteTimeUtc != written)
            {
                File.Delete(temp);
                return 0;
            }
            File.Move(temp, file, overwrite: true);
            return removed;
        }
        catch
        {
            try { File.Delete(temp); } catch (IOException) { }
            throw;
        }
        finally
        {
            try { Directory.Delete(lockDir); } catch (IOException) { }
        }
    }

    /// <summary>Makes the folder, failing when it is already there (the lock is taken).</summary>
    [System.Runtime.InteropServices.DllImport("kernel32.dll", EntryPoint = "CreateDirectoryW", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    static extern bool CreateDirectory(string path, IntPtr security);

    /// <summary>A line whose <c>display</c> (the prompt as typed) is one of Reframe's messages.</summary>
    static bool Reframes(byte[] line)
    {
        if (line.AsSpan().IndexOf("\"display\":\"["u8) < 0 && line.AsSpan().IndexOf("\"display\":\"<pasted_content"u8) < 0) return false;
        try
        {
            using var doc = JsonDocument.Parse(line.AsMemory(0, Trimmed(line)));
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object || !root.TryGetProperty("display", out var display)
                || display.ValueKind != JsonValueKind.String) return false;
            var shown = display.GetString();
            if (IsReframes(shown)) return true;
            // A long message shows only as Claude Code's placeholder; the text it stands for is in pastedContents.
            return shown is not null && Pasted.IsMatch(shown) && root.TryGetProperty("pastedContents", out var pasted)
                && pasted.ValueKind == JsonValueKind.Object && pasted.EnumerateObject().Count() == 1
                && pasted.EnumerateObject().First().Value is { ValueKind: JsonValueKind.Object } paste
                && paste.TryGetProperty("content", out var content) && content.ValueKind == JsonValueKind.String
                && IsReframesUnwrapped(content.GetString());
        }
        catch (JsonException)
        {
            return false;
        }
    }

    static int Trimmed(byte[] line)
    {
        var n = line.Length;
        while (n > 0 && line[n - 1] is 10 or 13) n--;
        return n;
    }

    /// <summary>The stream's lines as they are, each with its line ending (the last may have none).</summary>
    static IEnumerable<byte[]> Lines(Stream stream)
    {
        var buffer = new byte[1 << 16];
        var pending = new MemoryStream();
        int read;
        while ((read = stream.Read(buffer, 0, buffer.Length)) > 0)
        {
            var start = 0;
            for (var i = 0; i < read; i++)
            {
                if (buffer[i] != (byte)'\n') continue;
                pending.Write(buffer, start, i + 1 - start);
                yield return pending.ToArray();
                pending.SetLength(0);
                start = i + 1;
            }
            pending.Write(buffer, start, read - start);
        }
        if (pending.Length > 0) yield return pending.ToArray();
    }
}
