using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Long messages for threads go through a file (LongMessages).</summary>
public class LongMessagesTests
{
    static string TempDir() => Path.Combine(Path.GetTempPath(), $"longmessages-{Guid.NewGuid():N}");

    [Fact]
    public void A_short_message_is_typed_as_it_is()
    {
        var dir = TempDir();
        Assert.Equal("hello", LongMessages.Prepare("hello", dir, DateTimeOffset.Now));
        Assert.False(Directory.Exists(dir));
    }

    [Fact]
    public void A_long_message_is_written_and_pointed_at_keeping_the_header()
    {
        var dir = TempDir();
        try
        {
            var text = "[message from the Reframe thread \"eBook Backend\"; answer it with message_thread to \"eBook Backend\"]\n" + new string('x', 4000);
            var line = LongMessages.Prepare(text, dir, DateTimeOffset.Now)!;
            var file = Assert.Single(Directory.GetFiles(dir));
            Assert.Equal(text, File.ReadAllText(file));
            Assert.StartsWith("[message from the Reframe thread \"eBook Backend\"", line);
            Assert.Contains(file, line);
            Assert.True(line.Length < 400);
            // As a WSL thread reaches it.
            var wsl = LongMessages.Prepare(text, dir, DateTimeOffset.Now, p => "/mnt/x/" + Path.GetFileName(p))!;
            Assert.Contains("/mnt/x/", wsl);
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void The_file_names_its_recipient_and_is_marked_handled_after()
    {
        var dir = TempDir();
        try
        {
            var text = "[message from the Reframe thread \"Navic\"; answer it with message_thread to \"Navic\"]\n" + new string('x', 4000);
            string? written = null;
            var line = LongMessages.Prepare(text, dir, DateTimeOffset.Now, recipient: "eBook Backend", written: p => written = p)!;
            var file = Assert.Single(Directory.GetFiles(dir));
            Assert.Equal(file, written);
            // The pointer typed in is unchanged: the sender's header, then the file.
            Assert.StartsWith("[message from the Reframe thread \"Navic\"", line);
            Assert.Equal(LongMessages.ForLine("eBook Backend") + "\n\n" + text, File.ReadAllText(file));
            Assert.Contains("\"eBook Backend\" only", LongMessages.ForLine("eBook Backend"));

            var at = new DateTimeOffset(2026, 12, 3, 14, 18, 0, TimeSpan.Zero);
            Assert.True(LongMessages.MarkHandled(file, "eBook Backend", at, at.AddMinutes(1)));
            var marked = File.ReadAllText(file);
            Assert.StartsWith(LongMessages.ForLine("eBook Backend") + "\n\n" + text + "\n\n", marked);
            Assert.EndsWith(LongMessages.HandledLine("eBook Backend", at, at.AddMinutes(1)) + "\n", marked);
            Assert.Contains("not a new request", marked);
            Assert.False(LongMessages.MarkHandled(Path.Combine(dir, "gone.md"), "eBook Backend", at, at));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void A_first_prompt_goes_through_a_file_however_short_and_only_once()
    {
        var dir = TempDir();
        try
        {
            var text = "[opened by the Reframe thread \"A\"]\nanalyse this script";
            var line = LongMessages.Prepare(text, dir, DateTimeOffset.Now, inlineLimit: 0)!;
            Assert.StartsWith("[opened by the Reframe thread \"A\"]\n[Reframe: the message (", line);
            Assert.DoesNotContain("analyse this script", line);
            Assert.True(LongMessages.IsPointer(line));
            Assert.False(LongMessages.IsPointer(text));
            Assert.False(LongMessages.IsPointer("hello"));
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void Old_files_are_removed()
    {
        var dir = TempDir();
        try
        {
            Directory.CreateDirectory(dir);
            var old = Path.Combine(dir, "old.md");
            File.WriteAllText(old, "x");
            File.SetLastWriteTimeUtc(old, DateTime.UtcNow - LongMessages.KeepFor - TimeSpan.FromHours(1));
            var recent = Path.Combine(dir, "recent.md");
            File.WriteAllText(recent, "y");
            LongMessages.Prune(dir, DateTimeOffset.Now);
            Assert.False(File.Exists(old));
            Assert.True(File.Exists(recent));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void Handled_files_go_after_two_days_and_others_after_fourteen()
    {
        var dir = TempDir();
        try
        {
            Directory.CreateDirectory(dir);
            var at = DateTimeOffset.Now;
            string Write(string name, bool handled, TimeSpan age)
            {
                var path = Path.Combine(dir, name);
                File.WriteAllText(path, LongMessages.ForLine("Music Backend") + "\n\n" + new string('x', 3000));
                if (handled) Assert.True(LongMessages.MarkHandled(path, "Music Backend", at, at));
                File.SetLastWriteTimeUtc(path, DateTime.UtcNow - age);
                return path;
            }
            var day = TimeSpan.FromDays(1);
            var oldHandled = Write("old-handled.md", true, LongMessages.HandledKeepFor + day);
            var newHandled = Write("new-handled.md", true, LongMessages.HandledKeepFor - day);
            var oldOpen = Write("old-open.md", false, LongMessages.HandledKeepFor + day);
            LongMessages.Prune(dir, DateTimeOffset.Now);
            Assert.False(File.Exists(oldHandled));
            Assert.True(File.Exists(newHandled));
            Assert.True(File.Exists(oldOpen));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void A_message_for_a_thread_goes_in_its_inbox_and_names_its_id()
    {
        var dir = TempDir();
        try
        {
            var text = "[message from the Reframe thread \"Navic\"; answer it with message_thread to \"Navic\"]\n" + new string('x', 4000);
            var line = LongMessages.Prepare(text, dir, DateTimeOffset.Now, recipient: "Docs", inbox: "t1")!;
            var file = Assert.Single(Directory.GetFiles(Path.Combine(dir, "t1")));
            var id = Path.GetFileNameWithoutExtension(file);
            Assert.StartsWith("[message from the Reframe thread \"Navic\"", line);
            Assert.Contains($"call the read_message tool with id \"{id}\"", line);
            Assert.Contains(file, line);
            Assert.True(LongMessages.IsPointer(line));
            // Read with the tool (which removes it), the inbox left empty goes at the next prune.
            File.Delete(file);
            LongMessages.Prune(dir, DateTimeOffset.Now);
            Assert.False(Directory.Exists(Path.Combine(dir, "t1")));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }
}
