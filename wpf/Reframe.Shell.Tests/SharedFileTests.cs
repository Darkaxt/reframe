using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Small files that another program has open, or replaces, as they are read (#1108).</summary>
public sealed class SharedFileTests : IDisposable
{
    readonly string folder = Directory.CreateTempSubdirectory("shared-file-").FullName;

    string Name => Path.Combine(folder, "a.json");

    public SharedFileTests() => File.WriteAllText(Name, "one");

    public void Dispose() => Directory.Delete(folder, true);

    /// <summary>Closes the file in a moment, on a thread of its own: those of the pool can all be taken by other tests for longer than the patience.</summary>
    static Thread Soon(FileStream open)
    {
        var thread = new Thread(() =>
        {
            Thread.Sleep(100);
            open.Dispose();
        });
        thread.Start();
        return thread;
    }

    [Fact]
    public void Only_a_file_or_folder_that_is_missing_is_not_there()
    {
        Assert.Null(SharedFile.ReadText(Path.Combine(folder, "b.json")));
        Assert.Null(SharedFile.ReadText(Path.Combine(folder, "none", "a.json")));
        // Something is there, and File.Exists says no.
        Assert.Throws<UnauthorizedAccessException>(() => SharedFile.ReadText(folder));
    }

    [Fact]
    public void A_lock_that_is_released_has_no_effect_and_one_that_stays_is_an_error()
    {
        var held = new FileStream(Name, FileMode.Open, FileAccess.Read, FileShare.None);
        Assert.Throws<IOException>(() => SharedFile.ReadText(Name));
        var released = Soon(held);
        Assert.Equal("one", SharedFile.ReadText(Name));
        released.Join();
    }

    /// <summary>It shares reading and not deleting, so the file can be read and not replaced (#1116).</summary>
    [Fact]
    public void A_reader_that_closes_has_no_effect_on_a_replacement_and_one_that_stays_is_an_error()
    {
        var temp = Name + ".tmp";
        File.WriteAllText(temp, "two");
        var reader = new FileStream(Name, FileMode.Open, FileAccess.Read, FileShare.Read);
        Assert.True(Record.Exception(() => SharedFile.Replace(temp, Name)) is IOException or UnauthorizedAccessException);
        Assert.Equal("one", SharedFile.ReadText(Name));
        var closed = Soon(reader);
        SharedFile.Replace(temp, Name);
        closed.Join();
        Assert.Equal("two", SharedFile.ReadText(Name));
        Assert.False(File.Exists(temp));
    }

    [Fact]
    public void A_file_that_is_written_or_replaced_while_it_is_open_is_read()
    {
        using var open = new FileStream(Name, FileMode.Open, FileAccess.ReadWrite, FileShare.ReadWrite | FileShare.Delete);
        Assert.Equal("one", SharedFile.ReadText(Name));
        File.Move(Name, Name + ".old");
        File.WriteAllText(Name, "two");
        Assert.Equal("two", SharedFile.ReadText(Name));
    }
}
