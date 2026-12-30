using System.Diagnostics;

namespace Reframe.Shell.Core;

/// <summary>Reads and replaces the small files that another program, or another part of Reframe, may have open or be replacing just then (#1108).</summary>
public static class SharedFile
{
    static readonly TimeSpan Patience = TimeSpan.FromMilliseconds(500), Pause = TimeSpan.FromMilliseconds(20);

    /// <summary>The file's text; null only when the system says that it, or its folder, is not there. Any other <see cref="IOException"/> or
    /// <see cref="UnauthorizedAccessException"/> is tried again for up to half a second, and then thrown.</summary>
    /// <param name="patient">False: one attempt, for who comes back later.</param>
    public static string? ReadText(string file, bool patient = true)
    {
        try
        {
            return Patiently(() =>
            {
                using var reader = new StreamReader(new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete));
                return reader.ReadToEnd();
            }, patient);
        }
        catch (Exception e) when (IsMissing(e))
        {
            return null;
        }
    }

    /// <summary>Moves the finished <paramref name="temp"/> over the file, as patiently: whoever reads it without sharing its deletion blocks that
    /// (#1116).</summary>
    public static void Replace(string temp, string file, bool patient = true) => Patiently(() =>
    {
        File.Move(temp, file, true);
        return true;
    }, patient);

    static T Patiently<T>(Func<T> act, bool patient)
    {
        var since = Stopwatch.StartNew();
        while (true)
            try
            {
                return act();
            }
            catch (Exception e) when (patient && e is IOException or UnauthorizedAccessException && !IsMissing(e) && since.Elapsed < Patience)
            {
                Thread.Sleep(Pause);
            }
    }

    static bool IsMissing(Exception e) => e is FileNotFoundException or DirectoryNotFoundException;
}
