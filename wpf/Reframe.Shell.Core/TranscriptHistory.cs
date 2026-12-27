using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace Reframe.Shell.Core;

/// <summary>
/// A thread's conversation from before its last compaction, moved out of the transcript (<see cref="TranscriptKeep"/>
/// says which lines may go): <c>&lt;session&gt;/history/history.jsonl</c>, the lines byte for byte and in order, each
/// move appended after the last. The file is NTFS-compressed (any program reads it as plain text: a thread can search it
/// with grep), and <c>index.md</c> beside it lists each moved turn with its time, its line in the file and how it began.
/// The Chat view reads it and the transcript as one (<see cref="Open"/>), so the whole conversation is still there.
/// </summary>
public static class TranscriptHistory
{
    public const string FileName = "history.jsonl";

    /// <summary>The thread's history folder for <paramref name="transcript"/> (…/&lt;session&gt;.jsonl).</summary>
    public static string FolderOf(string transcript) =>
        Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "history");

    public static string FileOf(string transcript) => Path.Combine(FolderOf(transcript), FileName);

    /// <summary>The transcript to read: its history, when it has one, then the transcript itself, as one stream.</summary>
    public static Stream Open(string transcript)
    {
        var live = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1, FileOptions.SequentialScan);
        var history = FileOf(transcript);
        if (!File.Exists(history)) return live;
        try
        {
            return new Joined(new FileStream(history, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1, FileOptions.SequentialScan), live);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return live;
        }
    }

    /// <summary>Which file a transcript is, how long, and when it was written.</summary>
    public readonly record struct Stamp(ulong File, long Length, DateTime Written)
    {
        /// <summary>Whether it can be the same text gone on since <paramref name="before"/>: the client only adds to it. Another file in
        /// its place, a shorter one, or one written at the same length is not.</summary>
        public bool Continues(Stamp before) => File == before.File && (Length > before.Length || Length == before.Length && Written == before.Written);
    }

    public static Stamp StampOf(string transcript)
    {
        using var stream = Open(transcript);
        var live = stream is Joined joined ? joined.Live : (FileStream)stream;
        return new(GetFileInformationByHandle(live.SafeFileHandle, out var info) ? (ulong)info.IndexHigh << 32 | info.IndexLow : 0, stream.Length, Written(stream));
    }

    [StructLayout(LayoutKind.Sequential, Pack = 4)]
    struct FileInformation
    {
        public uint Attributes;
        public long Created, Accessed, Changed;
        public uint Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    static extern bool GetFileInformationByHandle(SafeFileHandle file, out FileInformation information);

    /// <summary>When an open transcript (<see cref="Open"/>) was last written.</summary>
    public static DateTime Written(Stream transcript) =>
        transcript is Joined joined ? joined.Written : File.GetLastWriteTimeUtc(((FileStream)transcript).SafeFileHandle);

    /// <summary>How long <see cref="Open"/>'s stream is.</summary>
    public static long Length(string transcript)
    {
        var history = new FileInfo(FileOf(transcript));
        return new FileInfo(transcript).Length + (history.Exists ? history.Length : 0);
    }

    /// <summary>Adds the moved lines (<paramref name="moved"/>, a file of them) to the history and returns its length
    /// before, to undo the addition with <see cref="Undo"/> if the transcript cannot be replaced.</summary>
    public static long Append(string transcript, string moved)
    {
        var folder = FolderOf(transcript);
        Directory.CreateDirectory(folder);
        using var output = new FileStream(FileOf(transcript), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.Read, 1 << 20);
        var before = output.Length;
        if (before == 0) Compress(output.SafeFileHandle);
        output.Seek(0, SeekOrigin.End);
        try
        {
            using (var input = new FileStream(moved, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20)) input.CopyTo(output);
            output.Flush(true);
        }
        catch
        {
            output.SetLength(before);
            throw;
        }
        return before;
    }

    public static void Undo(string transcript, long length)
    {
        using var output = new FileStream(FileOf(transcript), FileMode.Open, FileAccess.Write, FileShare.Read);
        output.SetLength(length);
    }

    /// <summary>The number of lines the history holds.</summary>
    public static int LineCount(string transcript)
    {
        var file = FileOf(transcript);
        if (!File.Exists(file)) return 0;
        using var input = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20);
        var buffer = new byte[1 << 20];
        var count = 0;
        int n;
        while ((n = input.Read(buffer, 0, buffer.Length)) > 0) count += buffer.AsSpan(0, n).Count((byte)'\n');
        return count;
    }

    /// <summary>One moved turn for <c>index.md</c>: its line in history.jsonl (from 1), when it was sent, who sent it and
    /// how it began.</summary>
    public sealed record Turn(int Line, DateTimeOffset? At, bool Mine, string Text);

    /// <summary>Adds a move's turns to <c>index.md</c>.</summary>
    public static void AppendIndex(string transcript, IReadOnlyList<Turn> turns, int firstLine, int lines, DateTimeOffset at)
    {
        var file = Path.Combine(FolderOf(transcript), TranscriptImages.IndexFile);
        var text = new StringBuilder();
        if (!File.Exists(file))
            text.Append("# This thread's conversation before its last compaction\n\n")
                .Append("Claude Code no longer reads this part of the transcript, so Reframe moved it into history.jsonl here, byte ")
                .Append("for byte and in order (one JSON line per entry, as in the transcript). Search it with grep, or read it from a ")
                .Append("line below. Each move lists the turns it took: when, the line in history.jsonl, who wrote it (you: the ")
                .Append("user; Reframe: a message Reframe typed in) and how it began.\n");
        text.Append(CultureInfo.InvariantCulture, $"\n## Moved {at.ToLocalTime():yyyy-MM-dd HH:mm}: lines {firstLine:N0} to {firstLine + lines - 1:N0}\n\n");
        foreach (var turn in turns)
            text.Append(CultureInfo.InvariantCulture, $"- {(turn.At is { } when ? when.ToLocalTime().ToString("yyyy-MM-dd HH:mm", CultureInfo.InvariantCulture) : "?")} · line {turn.Line:N0} · {(turn.Mine ? "you" : "Reframe")}: {turn.Text}\n");
        File.AppendAllText(file, text.ToString());
    }

    /// <summary>Turns NTFS compression on for the file (a no-op where the volume has none).</summary>
    static void Compress(SafeFileHandle handle)
    {
        short format = 1; // COMPRESSION_FORMAT_DEFAULT
        DeviceIoControl(handle, 0x9C040 /* FSCTL_SET_COMPRESSION */, ref format, sizeof(short), IntPtr.Zero, 0, out _, IntPtr.Zero);
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool DeviceIoControl(SafeFileHandle device, uint code, ref short input, int inputSize, IntPtr output, int outputSize, out int returned, IntPtr overlapped);

    /// <summary>Two files read as one: the history, then the transcript (which may grow meanwhile).</summary>
    sealed class Joined(FileStream first, FileStream second) : Stream
    {
        readonly long split = first.Length;
        long position;

        public FileStream Live => second;

        public DateTime Written => File.GetLastWriteTimeUtc(second.SafeFileHandle);

        public override bool CanRead => true;
        public override bool CanSeek => true;
        public override bool CanWrite => false;
        public override long Length => split + second.Length;

        public override long Position
        {
            get => position;
            set => position = Math.Max(0, value);
        }

        public override int Read(byte[] buffer, int offset, int count) => Read(buffer.AsSpan(offset, count));

        public override int Read(Span<byte> buffer)
        {
            if (buffer.IsEmpty) return 0;
            int n;
            if (position < split)
            {
                first.Position = position;
                n = first.Read(buffer[..(int)Math.Min(buffer.Length, split - position)]);
            }
            else
            {
                second.Position = position - split;
                n = second.Read(buffer);
            }
            position += n;
            return n;
        }

        public override long Seek(long offset, SeekOrigin origin) => Position = origin switch
        {
            SeekOrigin.Begin => offset,
            SeekOrigin.Current => position + offset,
            _ => Length + offset,
        };

        public override void Flush() { }
        public override void SetLength(long value) => throw new NotSupportedException();
        public override void Write(byte[] buffer, int offset, int count) => throw new NotSupportedException();

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                first.Dispose();
                second.Dispose();
            }
            base.Dispose(disposing);
        }
    }
}
