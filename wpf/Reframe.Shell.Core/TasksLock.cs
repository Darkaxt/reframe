using System.Globalization;
using System.Text;

namespace Reframe.Shell.Core;

/// <summary>The lock of the tasks folder. Every thread's reframe-host (its tasks/reserve.rs) and the shell change that folder at the same time:
/// whoever changes or deletes a task, or takes an id for a new one, holds it from its reading to its writing, and only for those few file
/// operations. Never twice in one call chain: the second would wait for the first.</summary>
public static class TasksLock
{
    /// <summary>Short, as it is waited for on the window's thread; the hosts wait longer.</summary>
    static readonly TimeSpan Patience = TimeSpan.FromSeconds(1);
    const int Again = 20;
    /// <summary>ERROR_SHARING_VIOLATION: another handle has it open.</summary>
    const int Taken = unchecked((int)0x80070020);

    /// <summary><c>tasks.lock</c> beside the folder <c>tasks</c>, where the watcher of that folder does not see it. It is never deleted.</summary>
    static string FileOf(string dir) => Path.TrimEndingDirectorySeparator(Path.GetFullPath(dir)) + ".lock";

    /// <summary>Holds it until it is disposed; the system frees it when the process dies. One that stays taken is an <see cref="IOException"/>.</summary>
    public static FileStream Hold(string dir)
    {
        var file = FileOf(dir);
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var until = DateTime.UtcNow + Patience;
        while (true)
        {
            try
            {
                return new FileStream(file, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None, 1);
            }
            catch (IOException e) when (e.HResult == Taken && DateTime.UtcNow < until)
            {
                Thread.Sleep(Again);
            }
        }
    }

    /// <summary>The number in a new task's id: <paramref name="now"/>, but always higher than the one before it, by whichever program, also when the
    /// clock was set back; so it is no time to go by (#1107). The last one is the text of the lock's file (the host's reserve.rs has the same).</summary>
    public static long Next(FileStream held, long now)
    {
        held.Position = 0;
        using var reader = new StreamReader(held, leaveOpen: true);
        var last = long.TryParse(reader.ReadToEnd().Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out var n) && n < long.MaxValue ? n : 0;
        var next = Math.Max(now, last + 1);
        var text = Encoding.ASCII.GetBytes(next.ToString(CultureInfo.InvariantCulture));
        held.Position = 0;
        held.Write(text);
        held.SetLength(text.Length);
        held.Flush();
        return next;
    }
}
