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
