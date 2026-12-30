using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ThreadNamesTests
{
    /// <summary>The same threads as the host's test has (delivery/tests.rs, a_threads_own_name_wins_over_a_folders).</summary>
    [Fact]
    public void A_threads_own_name_wins_over_a_folders()
    {
        const string docs = "aaaa1111-0000-4000-8000-000000000000", folder = "bbbb2222-0000-4000-8000-000000000000", shop = "cccc3333-0000-4000-8000-000000000000";
        SessionRecord[] threads =
        [
            new() { Id = docs, ClaudeSessionId = "c1", Name = "Docs", Cwd = @"D:\other" },
            new() { Id = folder, ClaudeSessionId = "c2", Cwd = @"D:\Docs" },
            new() { Id = shop, ClaudeSessionId = "c3", Cwd = @"D:\shop" },
        ];
        string[] Ids(string name) => [.. ThreadNames.Find("m1", name, threads).Select(r => r.Id)];
        Assert.Equal([docs], Ids("docs"));
        Assert.Equal([docs], Ids("Docs [aaaa]"));
        Assert.Empty(Ids("Docs [bbbb]"));
        Assert.Equal([folder], Ids(folder));
        Assert.Equal([shop], Ids("Shop"));
    }
}
