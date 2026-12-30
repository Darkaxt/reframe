using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What a session's start writes first: a file it can do without never stops it, any other does.</summary>
public sealed class SpawnFilesTests : IDisposable
{
    readonly string dir = Directory.CreateTempSubdirectory("reframe-spawn-files-").FullName;

    string Settings => Path.Combine(dir, "hooks", "s1.json");
    string Tools => Path.Combine(dir, "hooks", "s1-agy", "mcp.json");
    string Pages => Path.Combine(dir, "hooks", "s1-pages.txt");

    public void Dispose()
    {
        if (File.Exists(Pages)) File.SetAttributes(Pages, FileAttributes.Normal);
        Directory.Delete(dir, recursive: true);
    }

    SpawnPlans.Plan Plan(string? path = @"C:\w") => SpawnPlans.Parse(new JsonObject
    {
        ["ok"] = true, ["mode"] = "resume", ["file"] = "claude.exe", ["cwd"] = dir,
        ["env"] = new JsonObject { ["Path"] = @"C:\h\page-gate;C:\w", ["REFRAME_PAGES"] = Pages, ["REFRAME_SESSION"] = "s1" },
        ["settings"] = new JsonObject { ["file"] = Settings, ["content"] = "settings" },
        ["files"] = new JsonArray(
            new JsonObject { ["file"] = Pages, ["content"] = "new", ["without"] = new JsonObject { ["Path"] = path, ["REFRAME_PAGES"] = null } },
            new JsonObject { ["file"] = Tools, ["content"] = "tools" }),
    });

    static string[] Env(SpawnPlans.Plan plan) => [.. plan.Env.Select(e => $"{e.Key}={e.Value}")];

    [Fact]
    public async Task All_are_written()
    {
        var plan = Plan();
        Assert.Empty(await SpawnFiles.WriteAsync(plan));
        Assert.Equal(["settings", "new", "tools"], new[] { Settings, Pages, Tools }.Select(File.ReadAllText));
        Assert.Equal(["Path=C:\\h\\page-gate;C:\\w", $"REFRAME_PAGES={Pages}", "REFRAME_SESSION=s1"], Env(plan));
    }

    /// <summary>A resume finds the file of its last start held, protected against writing, or a folder in its place.</summary>
    [Theory]
    [InlineData("locked")]
    [InlineData("read-only")]
    [InlineData("a folder")]
    public async Task A_page_file_that_cannot_be_written_leaves_only_the_page_gate_out(string how)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(Pages)!);
        if (how == "a folder") Directory.CreateDirectory(Pages);
        else File.WriteAllText(Pages, "old");
        if (how == "read-only") File.SetAttributes(Pages, FileAttributes.ReadOnly);
        using var held = how == "locked" ? new FileStream(Pages, FileMode.Open, FileAccess.Read, FileShare.None) : null;

        var plan = Plan();
        var note = Assert.Single(await SpawnFiles.WriteAsync(plan));
        Assert.StartsWith("starts without s1-pages.txt: ", note);
        Assert.Equal([@"Path=C:\w", "REFRAME_SESSION=s1"], Env(plan));
        Assert.Equal(["settings", "tools"], new[] { Settings, Tools }.Select(File.ReadAllText));
        // Windows without a PATH of its own.
        var bare = Plan(path: null);
        await SpawnFiles.WriteAsync(bare);
        Assert.Equal(["REFRAME_SESSION=s1"], Env(bare));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_required_file_that_cannot_be_written_still_fails_the_start(bool settings)
    {
        var file = settings ? Settings : Tools;
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        using var held = new FileStream(file, FileMode.Create, FileAccess.Write, FileShare.None);
        await Assert.ThrowsAsync<IOException>(() => SpawnFiles.WriteAsync(Plan()));
    }
}
