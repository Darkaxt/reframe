using System.Security.Cryptography;

namespace Reframe.Shell.Core;

/// <summary>Reads what a transcript gained since the last look. It remembers how the text before its place ended, so a
/// transcript written anew at the same or a greater length is noticed too, and one that did not change is not read.</summary>
public sealed class TranscriptTail
{
    const int Marked = 64 * 1024;
    long length = -1;
    DateTime written;
    byte[] mark = [];

    /// <summary>Where the next read starts: after the last complete line read.</summary>
    public long Offset { get; private set; }

    /// <summary>Goes on from <paramref name="offset"/>, up to which the file was read otherwise.</summary>
    public void Start(string path, long offset)
    {
        using var stream = TranscriptHistory.Open(path);
        Offset = Math.Min(offset, stream.Length);
        mark = MarkOf(stream, Offset);
        length = -1;
    }

    /// <summary>The complete new lines; WasReset when the file is another one now and has to be read from the start.</summary>
    public TranscriptRead Read(string path)
    {
        try
        {
            using var stream = TranscriptHistory.Open(path);
            var (now, at) = (stream.Length, TranscriptHistory.Written(stream));
            if (now == length && at == written) return new TranscriptRead([], Offset, false);
            if (now < Offset || !mark.AsSpan().SequenceEqual(MarkOf(stream, Offset)))
            {
                (Offset, length, mark) = (0, -1, []);
                return new TranscriptRead([], 0, true);
            }
            var read = TranscriptReader.Read(stream, Offset);
            if (read.NewOffset != Offset)
            {
                Offset = read.NewOffset;
                mark = MarkOf(stream, Offset);
            }
            (length, written) = (now, at);
            return read;
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
            return new TranscriptRead([], Offset, false);
        }
    }

    static byte[] MarkOf(Stream stream, long offset)
    {
        if (offset <= 0) return [];
        var from = Math.Max(0, offset - Marked);
        var bytes = new byte[offset - from];
        stream.Seek(from, SeekOrigin.Begin);
        var n = stream.ReadAtLeast(bytes, bytes.Length, throwOnEndOfStream: false);
        return SHA256.HashData(bytes.AsSpan(0, n));
    }
}
