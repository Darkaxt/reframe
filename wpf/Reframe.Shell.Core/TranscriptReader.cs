using System.Text;

namespace Reframe.Shell.Core;

/// <summary>What one read of the transcript produced.</summary>
/// <param name="Lines">The complete new lines (no line terminator, blanks dropped).</param>
/// <param name="NewOffset">The byte offset to store and pass to the next read.</param>
/// <param name="WasReset">True when the file was shorter than the stored offset, so the read restarted at 0 and the caller should <see cref="TranscriptModel.Reset"/> before appending.</param>
public sealed record TranscriptRead(IReadOnlyList<string> Lines, long NewOffset, bool WasReset);

/// <summary>
/// Tails a UTF-8 JSONL transcript by byte offset. Only complete lines (ended by a newline) are returned; a partial
/// last line stays unread until its newline arrives. A file shorter than the offset means it was truncated or
/// rewritten (compaction), so reading restarts at 0. A rewrite that is not shorter cannot be detected here. The part of
/// the conversation Reframe moved out of the transcript (<see cref="TranscriptHistory"/>) is read as its start.
/// </summary>
public static class TranscriptReader
{
    /// <summary>The most one read takes (the end of a longer transcript): the view shows the recent part of it.</summary>
    public const int MaxRead = 8 * 1024 * 1024;

    /// <summary>Reads from the file at <paramref name="path"/>. A missing file reads as no new lines at the same offset.</summary>
    public static TranscriptRead Read(string path, long offset)
    {
        try
        {
            using var stream = TranscriptHistory.Open(path);
            return Read(stream, offset);
        }
        catch (FileNotFoundException)
        {
            return new TranscriptRead(Array.Empty<string>(), offset, false);
        }
        catch (DirectoryNotFoundException)
        {
            return new TranscriptRead(Array.Empty<string>(), offset, false);
        }
    }

    /// <summary>The complete lines between <paramref name="from"/> and <paramref name="to"/> (an offset a read returned): a line
    /// cut by <paramref name="from"/> is left out. For the Chat view's earlier part, loaded when asked for.</summary>
    public static IReadOnlyList<string> ReadRange(string path, long from, long to)
    {
        using var stream = TranscriptHistory.Open(path);
        from = Math.Max(0, from);
        to = Math.Min(to, stream.Length);
        if (to <= from) return [];
        // From the byte before: a line that starts exactly at from is whole.
        var lead = from > 0 ? 1 : 0;
        stream.Seek(from - lead, SeekOrigin.Begin);
        var buffer = new byte[to - from + lead];
        var total = 0;
        while (total < buffer.Length)
        {
            var n = stream.Read(buffer, total, buffer.Length - total);
            if (n <= 0) break;
            total += n;
        }
        var start = lead == 0 || buffer[0] == (byte)'\n' ? lead : Array.IndexOf(buffer, (byte)'\n', 0, total) + 1;
        if (start <= 0 && lead > 0) return [];
        var lines = new List<string>();
        for (int i = start; i < total; i++)
        {
            if (buffer[i] != (byte)'\n') continue;
            int end = i;
            if (end > start && buffer[end - 1] == (byte)'\r') end--;
            if (end > start)
            {
                var text = Encoding.UTF8.GetString(buffer, start, end - start);
                if (!string.IsNullOrWhiteSpace(text)) lines.Add(text);
            }
            start = i + 1;
        }
        return lines;
    }

    /// <summary>Where the line starts that goes on at <paramref name="at"/> (at itself, when one starts there): a read from there
    /// misses nothing. -1 when that is more than <paramref name="most"/> bytes before.</summary>
    public static long LineStart(Stream stream, long at, long most = long.MaxValue)
    {
        at = Math.Min(at, stream.Length);
        var buffer = new byte[64 * 1024];
        for (var end = at; end > 0;)
        {
            if (at - end > most) return -1;
            var from = Math.Max(0, end - buffer.Length);
            stream.Seek(from, SeekOrigin.Begin);
            var n = stream.ReadAtLeast(buffer.AsSpan(0, (int)(end - from)), (int)(end - from), throwOnEndOfStream: false);
            if (buffer.AsSpan(0, n).LastIndexOf((byte)'\n') is >= 0 and var newline) return from + newline + 1;
            end = from;
        }
        return 0;
    }

    /// <summary>Where the line ends that <paramref name="at"/> is in (at itself, when one ends there): the start of the next, or the
    /// end of the file.</summary>
    public static long LineEnd(Stream stream, long at)
    {
        if (at <= 0 || at >= stream.Length) return Math.Clamp(at, 0, stream.Length);
        var buffer = new byte[64 * 1024];
        stream.Seek(at - 1, SeekOrigin.Begin);
        for (var from = at - 1; stream.Read(buffer) is > 0 and var n; from += n)
            if (buffer.AsSpan(0, n).IndexOf((byte)'\n') is >= 0 and var newline) return from + newline + 1;
        return stream.Length;
    }

    /// <summary>One complete line of the file (without its terminator) and the offset it starts at.</summary>
    public delegate void LineAt(long offset, ReadOnlySpan<byte> line);

    /// <summary>Streams the complete lines between <paramref name="from"/> and <paramref name="to"/> (or the file's end) to
    /// <paramref name="each"/>, in small buffers; a line cut by <paramref name="from"/> is left out, blank lines too.
    /// Returns the offset after the last complete line read: where the next read starts.</summary>
    public static long Scan(string path, long from, long to, LineAt each)
    {
        using var stream = TranscriptHistory.Open(path);
        return Scan(stream, from, to, each);
    }

    public static long Scan(Stream stream, long from, long to, LineAt each)
    {
        from = Math.Max(0, from);
        to = Math.Min(to, stream.Length);
        if (to <= from) return from;
        var skip = false;
        if (from > 0)
        {
            stream.Seek(from - 1, SeekOrigin.Begin);
            skip = stream.ReadByte() != '\n';
        }
        else stream.Seek(0, SeekOrigin.Begin);
        var buffer = new byte[256 * 1024];
        var length = 0;
        var bufferAt = from;
        var done = from;
        while (true)
        {
            if (length == buffer.Length) Array.Resize(ref buffer, buffer.Length * 2);
            var want = (int)Math.Min(buffer.Length - length, to - (bufferAt + length));
            var n = want > 0 ? stream.Read(buffer, length, want) : 0;
            if (n <= 0) break;
            length += n;
            var lineStart = 0;
            while (buffer.AsSpan(lineStart, length - lineStart).IndexOf((byte)'\n') is var newline and >= 0)
            {
                var line = buffer.AsSpan(lineStart, newline);
                if (line.Length > 0 && line[^1] == (byte)'\r') line = line[..^1];
                if (skip) skip = false;
                else if (line.IndexOfAnyExcept(" \t"u8) >= 0) each(bufferAt + lineStart, line);
                lineStart += newline + 1;
                done = bufferAt + lineStart;
            }
            Buffer.BlockCopy(buffer, lineStart, buffer, 0, length - lineStart);
            bufferAt += lineStart;
            length -= lineStart;
        }
        return done;
    }

    /// <summary>Reads from a seekable stream.</summary>
    public static TranscriptRead Read(Stream stream, long offset)
    {
        bool reset = false;
        if (offset < 0 || stream.Length < offset)
        {
            offset = 0;
            reset = true;
        }

        long remaining = stream.Length - offset;
        if (remaining <= 0) return new TranscriptRead(Array.Empty<string>(), offset, reset);
        // A long transcript (or a long gap) is read from its last MaxRead bytes only, from the first whole line in them.
        var skipPartial = false;
        if (remaining > MaxRead)
        {
            offset = stream.Length - MaxRead;
            remaining = MaxRead;
            skipPartial = true;
        }

        stream.Seek(offset, SeekOrigin.Begin);
        var buffer = new byte[remaining];
        int total = 0;
        while (total < buffer.Length)
        {
            int n = stream.Read(buffer, total, buffer.Length - total);
            if (n <= 0) break;
            total += n;
        }

        int lastNewline = total == 0 ? -1 : Array.LastIndexOf(buffer, (byte)'\n', total - 1);
        if (total == 0 || lastNewline < 0) return new TranscriptRead(Array.Empty<string>(), offset, reset);

        var lines = new List<string>();
        int start = skipPartial ? Array.IndexOf(buffer, (byte)'\n', 0, lastNewline + 1) + 1 : 0;
        for (int i = 0; i <= lastNewline; i++)
        {
            if (buffer[i] != (byte)'\n') continue;
            int end = i;
            if (end > start && buffer[end - 1] == (byte)'\r') end--;
            if (end > start)
            {
                var text = Encoding.UTF8.GetString(buffer, start, end - start);
                if (!string.IsNullOrWhiteSpace(text)) lines.Add(text);
            }
            start = i + 1;
        }

        return new TranscriptRead(lines, offset + lastNewline + 1, reset);
    }
}
