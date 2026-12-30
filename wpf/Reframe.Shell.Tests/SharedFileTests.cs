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

    [Fact]
    public void Only_a_file_or_folder_that_is_missing_is_not_there()
    {
        Assert.Null(SharedFile.ReadText(Path.Combine(folder, "b.json")));
        Assert.Null(SharedFile.ReadText(Path.Combine(folder, "none", "a.json")));
        // Something is there, and File.Exists says no.
        Assert.Throws<UnauthorizedAccessException>(() => SharedFile.ReadText(folder));
    }

    [Fact]
    public async Task A_lock_that_is_released_has_no_effect_and_one_that_stays_is_an_error()
    {
        var held = new FileStream(Name, FileMode.Open, FileAccess.Read, FileShare.None);
        Assert.Throws<IOException>(() => SharedFile.ReadText(Name));
        var released = Task.Run(async () =>
        {
            await Task.Delay(100);
            held.Dispose();
        });
        Assert.Equal("one", SharedFile.ReadText(Name));
        await released;
    }

    /// <summary>It shares reading and not deleting, so the file can be read and not replaced (#1116).</summary>
    [Fact]
    public async Task A_reader_that_closes_has_no_effect_on_a_replacement_and_one_that_stays_is_an_error()
    {
        var temp = Name + ".tmp";
        File.WriteAllText(temp, "two");
        var reader = new FileStream(Name, FileMode.Open, FileAccess.Read, FileShare.Read);
        Assert.True(Record.Exception(() => SharedFile.Replace(temp, Name)) is IOException or UnauthorizedAccessException);
        Assert.Equal("one", SharedFile.ReadText(Name));
        var closed = Task.Run(async () =>
        {
            await Task.Delay(100);
            reader.Dispose();
        });
        SharedFile.Replace(temp, Name);
        await closed;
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
