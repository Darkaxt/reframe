using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What Reframe saved for sessions goes by its age, never what an unsent message needs, and only files of threads that are gone.</summary>
public sealed class DropsCleanupTests : IDisposable
{
    static readonly DateTime Now = new(2026, 12, 29, 6, 0, 0, DateTimeKind.Utc);
    readonly string folder = Directory.CreateTempSubdirectory("reframe-cleanup-").FullName;

    string Root => Path.Combine(folder, "reframe-drops");
    string DraftFiles => Directory.CreateDirectory(Path.Combine(folder, "drafts")).FullName;

    public void Dispose() => Directory.Delete(folder, true);

    string Drop(int days)
    {
        var file = Drops.Save("picture.png", [1], Root)!;
        Directory.SetLastWriteTimeUtc(Path.GetDirectoryName(file)!, Now.AddDays(-days));
        return file;
    }

    /// <summary>As the host does it: by the age that each has when it is asked.</summary>
    static Task<int?> Host(string dir, TimeSpan keep)
    {
        var old = Directory.EnumerateDirectories(dir).Where(d => Now - Directory.GetLastWriteTimeUtc(d) > keep).ToList();
        old.ForEach(d => Directory.Delete(d, true));
        return Task.FromResult<int?>(old.Count);
    }

    [Fact]
    public async Task What_an_unsent_message_needs_is_marked_as_used_before_the_old_ones_go()
    {
        var drafts = new ChatDrafts(DraftFiles, write: (_, _) => { });
        string image = Drop(90), waiting = Drop(90), inText = Drop(90), unreadable = Drop(90), held = Drop(90), old = Drop(31), young = Drop(29);
        drafts.Attach("a", [image]);
        drafts.Edit("a", $"Look at \"{inText}\"", 0);
        drafts.Begin("b", "c", "This one.", [waiting]);
        // A draft that could not be read is kept beside the new one, and needs its picture still.
        File.WriteAllText(Path.Combine(DraftFiles, "x.json.unreadable"), "{ \"Images\": [\"" + unreadable.Replace("\\", "\\\\") + "\"");
        var inWsl = "/mnt/c/Temp/reframe-drops/" + Path.GetFileName(Path.GetDirectoryName(held)) + "/picture.png";
        Assert.Equal(1, await DropsCleanup.RunAsync([drafts.Everything(), inWsl], DraftFiles, Host, Root, Now));
        Assert.All([image, waiting, inText, unreadable, held, young], f => Assert.True(File.Exists(f)));
        Assert.False(File.Exists(old));
        // Sent or given up: from then on its age counts.
        Assert.Equal(TimeSpan.FromDays(30), DropsCleanup.KeepFor);
        Assert.Equal(Now, Directory.GetLastWriteTimeUtc(Path.GetDirectoryName(image)!));
    }

    [Fact]
    public async Task Nothing_goes_while_a_draft_cannot_be_read()
    {
        var needed = Drop(90);
        var file = Path.Combine(DraftFiles, "a.json");
        File.WriteAllText(file, needed);
        using (File.Open(file, FileMode.Open, FileAccess.Read, FileShare.None))
            Assert.Null(await DropsCleanup.RunAsync([], DraftFiles, (_, _) => throw new InvalidOperationException("asked"), Root, Now));
        Assert.True(File.Exists(needed));
    }

    [Fact]
    public async Task Drops_behind_a_message_pointer_are_preserved_and_unreadable_pointer_skips_cleanup()
    {
        var msgDir = Path.Combine(folder, "messages");
        string inPointer = Drop(90), inInboxPointer = Drop(90), old = Drop(31);
        var pointer = LongMessages.Prepare($"Look at {inPointer}", msgDir, Now, inlineLimit: 0)!;
        var inboxPointer = LongMessages.Prepare($"Also {inInboxPointer}", msgDir, Now, inlineLimit: 0, inbox: "t1")!;
        Assert.True(LongMessages.IsPointer(pointer));
        Assert.True(LongMessages.IsPointer(inboxPointer));

        Assert.Equal(1, await DropsCleanup.RunAsync([pointer, inboxPointer], DraftFiles, Host, Root, Now));
        Assert.True(File.Exists(inPointer));
        Assert.True(File.Exists(inInboxPointer));
        Assert.False(File.Exists(old));

        // If a pointer's file is already gone (message was read/pruned), cleanup still runs.
        var goneOld = Drop(90);
        File.Delete(LongMessages.PointerPath(pointer)!);
        Assert.Equal(1, await DropsCleanup.RunAsync([pointer], DraftFiles, Host, Root, Now));
        Assert.False(File.Exists(goneOld));

        // If a pointer's file exists but cannot be read, delete nothing in that run.
        var lockedOld = Drop(90);
        using (File.Open(LongMessages.PointerPath(inboxPointer)!, FileMode.Open, FileAccess.Read, FileShare.None))
            Assert.Null(await DropsCleanup.RunAsync([inboxPointer], DraftFiles, (_, _) => throw new InvalidOperationException("asked"), Root, Now));
        Assert.True(File.Exists(lockedOld));

        // Reusing an old drop path refreshes its folder write time.
        var reused = Drop(90);
        Drops.Touch(reused, Root, Now);
        Assert.Equal(Now, Directory.GetLastWriteTimeUtc(Path.GetDirectoryName(reused)!));
    }

    [Theory]
    [InlineData(0, null)]
    [InlineData(1, null)]
    [InlineData(2, 2)]
    public async Task An_older_host_that_knows_only_seven_days_is_not_asked(int version, int? removed)
    {
        await using var host = new FakeHost { Cleanup = version };
        await using var connection = await HostConnection.ConnectAsync(host.PipeName, FakeHost.Token);
        Assert.Equal(removed, await new HostServices(connection).CleanDropsAsync(@"C:\none", DropsCleanup.KeepFor));
        var asked = host.Requests.Where(r => (string?)r["method"] == "files").ToList();
        Assert.Equal(removed is null ? 0 : 1, asked.Count);
        if (removed is not null)
        {
            Assert.Equal(30 * 24 * 60 * 60_000d, (double)asked[0]["params"]!["keepMs"]!);
            Assert.Null(asked[0]["params"]!["hooks"]);
        }
    }

    [Fact]
    public void Hook_files_go_only_with_threads_that_are_not_known_and_not_just_written()
    {
        string listed = Guid.NewGuid().ToString(), running = Guid.NewGuid().ToString(), gone = Guid.NewGuid().ToString(), starting = Guid.NewGuid().ToString();
        string PathOf(string leaf) => Path.Combine(folder, leaf);
        foreach (var leaf in new[] { listed + ".json", running + ".json", gone + ".json", gone + "-skills.md", gone + "-pages.txt", running + "-pages.txt", starting + ".json", "notes.json" })
        {
            File.WriteAllText(PathOf(leaf), "{}");
            File.SetLastWriteTimeUtc(PathOf(leaf), leaf.StartsWith(starting) ? Now.AddMinutes(-5) : Now.AddDays(-3));
        }
        foreach (var id in new[] { running, gone })
        {
            Directory.CreateDirectory(PathOf(id + "-agy"));
            Directory.SetLastWriteTimeUtc(PathOf(id + "-agy"), Now.AddDays(-3));
        }
        Assert.Equal(4, ThreadLeftovers.Prune(folder, new HashSet<string> { listed, running }, Now));
        Assert.All([listed + ".json", running + ".json", running + "-pages.txt", starting + ".json", "notes.json"], leaf => Assert.True(File.Exists(PathOf(leaf))));
        Assert.True(Directory.Exists(PathOf(running + "-agy")));
        Assert.False(Directory.Exists(PathOf(gone + "-agy")));
    }

    [Fact]
    public void Unreadable_terminal_drafts_skip_cleanup()
    {
        const string rule = "────────────────────────";
        // Paste placeholder in Claude or Gemini prompt.
        Assert.True(DropsCleanup.ScreenDraftUnread($"{rule}\r\n❯ [Pasted text #3 +2 lines]\r\n{rule}", 10));
        Assert.True(DropsCleanup.ScreenDraftUnread($"{rule}\r\n❯ look at [Pasted text #1 3000 chars]\r\n{rule}", 10));
        // Cropped prompt (Claude and Gemini forms).
        Assert.True(DropsCleanup.ScreenDraftUnread($"─── ↑ 3 more ───────────\r\n  tail line\r\n{rule}", 10));
        Assert.True(DropsCleanup.ScreenDraftUnread($"{rule}\r\n> ↑ 3 more\r\n  tail line\r\n{rule}", 10, gemini: true));
        // Stashed draft (Ctrl+S).
        Assert.True(DropsCleanup.ScreenDraftUnread($"  draft stashed\r\n{rule}\r\n❯ \r\n{rule}", 10));
        // Normal readable prompt with a drop path.
        Assert.False(DropsCleanup.ScreenDraftUnread($"{rule}\r\n❯ see C:\\Temp\\reframe-drops\\abc\\picture.png\r\n{rule}", 10));
    }
}
