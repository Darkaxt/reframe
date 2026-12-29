using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A restarted shell keeps the user's unsent prompts theirs.</summary>
public class UnsentDraftsTests
{
    [Fact]
    public void Kept_prompts_stay_until_the_start_is_done_and_none_removes_the_file()
    {
        var dir = Directory.CreateTempSubdirectory("reframe-unsent-");
        try
        {
            var file = Path.Combine(dir.FullName, UnsentDrafts.FileName);
            UnsentDrafts.Save(file, [new("s1", 42), new("s2", 7)]);
            Assert.Equal([new UnsentDrafts.Entry("s1", 42), new UnsentDrafts.Entry("s2", 7)], UnsentDrafts.Read(file));
            // A start that fails before it is done finds them again.
            Assert.Equal([new UnsentDrafts.Entry("s1", 42), new UnsentDrafts.Entry("s2", 7)], UnsentDrafts.Read(file));
            // A prompt held only for a key whose effect is not known; an older file does not say, and counts as written.
            UnsentDrafts.Save(file, [new("s1", 42, false)]);
            Assert.Equal([new UnsentDrafts.Entry("s1", 42, false)], UnsentDrafts.Read(file));
            File.WriteAllText(file, "[{\"sessionId\":\"s1\",\"pid\":42}]");
            Assert.Equal([new UnsentDrafts.Entry("s1", 42, true)], UnsentDrafts.Read(file));
            UnsentDrafts.Save(file, []);
            Assert.False(File.Exists(file));
            Assert.Empty(UnsentDrafts.Read(file));
            File.WriteAllText(file, "not json");
            Assert.Empty(UnsentDrafts.Read(file));
        }
        finally
        {
            dir.Delete(true);
        }
    }

    [Fact]
    public void A_restored_prompt_is_the_users_until_sent_and_only_unsent_ones_are_listed()
    {
        var id = "unsent-" + Guid.NewGuid();
        var other = "typed-" + Guid.NewGuid();
        InputGuard.NoteUser(other, "hi\r");
        Assert.DoesNotContain(other, InputGuard.Unsent());
        InputGuard.Restore(id);
        Assert.Contains(id, InputGuard.Unsent());
        Assert.True(InputGuard.UserWrote(id));
        InputGuard.Restore(id, wrote: false);
        Assert.Contains(id, InputGuard.Unsent());
        Assert.False(InputGuard.UserWrote(id));
        Assert.True(InputGuard.UserOwns(id, DateTimeOffset.Now + TimeSpan.FromHours(1)));
        InputGuard.NoteUser(id, "\r");
        Assert.DoesNotContain(id, InputGuard.Unsent());
        Assert.False(InputGuard.UserOwns(id, DateTimeOffset.Now + TimeSpan.FromHours(1)));
        InputGuard.Forget(id);
        InputGuard.Forget(other);
    }
}
