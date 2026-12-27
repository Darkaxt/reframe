using System.Security.Cryptography;

namespace Reframe.Shell.Core;

/// <summary>Reads what a transcript gained since the last look. It remembers what the text it has read says (up to
/// <see cref="Checked"/> of it), so a transcript written anew at the same or a greater length is noticed too, wherever it
/// differs, and one that did not change is not read.</summary>
public sealed class TranscriptTail
{
    /// <summary>How much of the text before its place is compared when the file changed: what a view holds of it.</summary>
    public const int Checked = 4 * 1024 * 1024;
    long length = -1, start;
    DateTime written;
    byte[] mark = [];

    /// <summary>Where the next read starts: after the last complete line read.</summary>
    public long Offset { get; private set; }

    /// <summary>Goes on from <paramref name="offset"/>, up to which the file was read otherwise, from <paramref name="from"/> on.</summary>
    public void Start(string path, long from, long offset)
    {
        using var stream = TranscriptHistory.Open(path);
        Offset = Math.Min(offset, stream.Length);
        start = Math.Clamp(from, Math.Max(0, Offset - Checked), Offset);
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        Add(hash, stream, start, Offset);
        mark = hash.GetCurrentHash();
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
            using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
            if (now >= Offset) Add(hash, stream, start, Offset);
            if (now < Offset || Offset > start && !mark.AsSpan().SequenceEqual(hash.GetCurrentHash()))
            {
                (Offset, start, length, mark) = (0, 0, -1, []);
                return new TranscriptRead([], 0, true);
            }
            var read = TranscriptReader.Read(stream, Offset);
            if (read.NewOffset != Offset)
            {
                // The part compared grows with the conversation, and starts later once it is twice as long as it has to be.
                if (read.NewOffset - start > 2L * Checked)
                {
                    start = read.NewOffset - Checked;
                    hash.GetHashAndReset();
                    Add(hash, stream, start, read.NewOffset);
                }
                else Add(hash, stream, Offset, read.NewOffset);
                (Offset, mark) = (read.NewOffset, hash.GetCurrentHash());
            }
            (length, written) = (now, at);
            return read;
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
            return new TranscriptRead([], Offset, false);
        }
    }

    static void Add(IncrementalHash hash, Stream stream, long from, long to)
    {
        var buffer = new byte[(int)Math.Clamp(to - from, 0, 256 * 1024)];
        stream.Seek(from, SeekOrigin.Begin);
        for (var left = to - from; left > 0;)
        {
            var n = stream.Read(buffer, 0, (int)Math.Min(left, buffer.Length));
            if (n <= 0) return;
            hash.AppendData(buffer, 0, n);
            left -= n;
        }
    }
}
