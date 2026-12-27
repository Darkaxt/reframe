using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class ChatDraftsTests : IDisposable
{
    readonly string folder = Path.Combine(Path.GetTempPath(), "reframe-drafts-" + Guid.NewGuid().ToString("N"));
    DateTimeOffset now = new(2026, 12, 1, 8, 0, 0, 200, TimeSpan.Zero);

    public void Dispose()
    {
        foreach (var drafts in made) Assert.True(drafts.Written().Wait(TimeSpan.FromSeconds(10)));
        if (Directory.Exists(folder)) Directory.Delete(folder, true);
    }

    readonly List<ChatDrafts> made = [];

    ChatDrafts New(Action<string, string?>? write = null)
    {
        made.Add(new(folder, () => now, write));
        return made[^1];
    }

    /// <summary>What another start of Reframe finds.</summary>
    ChatDrafts Restarted(ChatDrafts drafts, params string[] known)
    {
        Assert.True(drafts.Written().Wait(TimeSpan.FromSeconds(10)));
        var again = New();
        again.Load(known.Contains);
        return again;
    }

    static IReadOnlyList<SentMessage> Sent(params string[] texts) => [.. texts.Select((t, n) => new SentMessage("k" + n, t))];

    static ChatDrafts.Record Shown(string key, DateTimeOffset at, string text) => new(key, at, text);

    [Fact]
    public void Typing_without_a_pause_is_written_every_second()
    {
        var drafts = New();
        for (var n = 1; n <= 50; n++)
        {
            drafts.Edit("a", new string('x', n), n);
            now += TimeSpan.FromMilliseconds(200);
            if (drafts.NextWrite <= now) drafts.WriteDue();
            Assert.True(drafts.Written().Wait(TimeSpan.FromSeconds(10)));
        }
        // A crash now: nothing more is written.
        var kept = Restarted(drafts, "a").Of("a");
        Assert.InRange(kept.Text.Length, 45, 50);
        Assert.Equal(kept.Text.Length, kept.Caret);
    }

    [Fact]
    public void A_draft_belongs_to_its_thread_and_goes_with_it()
    {
        var drafts = New();
        drafts.Edit("a", "one", 3);
        drafts.Edit("b", "two", 1);
        Assert.True(drafts.Flush(TimeSpan.FromSeconds(10)));
        drafts.Retire("a");
        var again = Restarted(drafts, "a", "b");
        Assert.Equal(("", "two", 1), (again.Of("a").Text, again.Of("b").Text, again.Of("b").Caret));
        // A thread that is no more leaves no file.
        Assert.Equal("", Restarted(again, "a").Of("b").Text);
        Assert.Empty(Directory.GetFiles(folder));
    }

    [Fact]
    public void A_write_that_waited_does_not_bring_a_retired_draft_back()
    {
        using var held = new ManualResetEventSlim();
        var written = new List<string?>();
        var drafts = New((_, text) =>
        {
            held.Wait();
            lock (written) written.Add(text);
        });
        drafts.Edit("a", "first", 5);
        drafts.WriteDue(all: true);
        Thread.Sleep(50); // the worker is in the first write
        drafts.Edit("a", "second", 6);
        drafts.WriteDue(all: true);
        drafts.Retire("a");
        held.Set();
        Assert.True(drafts.Written().Wait(TimeSpan.FromSeconds(10)));
        Assert.Null(written[^1]);
        Assert.DoesNotContain(written, t => t?.Contains("second") == true);
    }

    [Fact]
    public void An_unreadable_file_is_left_alone()
    {
        Directory.CreateDirectory(folder);
        File.WriteAllText(Path.Combine(folder, "a.json"), "{ not json");
        File.WriteAllText(Path.Combine(folder, "b.json"), """{"Text":"kept","Caret":2}""");
        var drafts = New();
        drafts.Load(_ => true);
        Assert.Equal(("", "kept"), (drafts.Of("a").Text, drafts.Of("b").Text));
        Assert.True(File.Exists(Path.Combine(folder, "a.json")));
    }

    [Fact]
    public void Walking_the_sent_messages_loses_nothing()
    {
        var drafts = New();
        var sent = Sent("old", "new");
        drafts.Edit("a", "mine", 4);
        Assert.True(drafts.Up("a", sent));
        Assert.Equal("new", drafts.Of("a").Text);
        drafts.Edit("a", "new, changed", 3);
        Assert.True(drafts.Up("a", sent));
        Assert.Equal("old", drafts.Of("a").Text);
        Assert.False(drafts.Up("a", sent));
        // A restart in the middle of the walk.
        drafts.WriteDue(all: true);
        drafts = Restarted(drafts, "a");
        Assert.True(drafts.Of("a").Unsent);
        Assert.True(drafts.Down("a", sent));
        Assert.Equal(("new, changed", 3), (drafts.Of("a").Text, drafts.Of("a").Caret));
        Assert.True(drafts.Down("a", sent));
        Assert.Equal("mine", drafts.Of("a").Text);
        Assert.True(drafts.Up("a", sent));
        Assert.Equal("new, changed", drafts.Of("a").Text);
        Assert.True(drafts.Down("a", sent));
        Assert.False(drafts.Down("a", sent));
        Assert.Equal("mine", drafts.Of("a").Text);
    }

    [Fact]
    public void A_recalled_message_is_not_an_unsent_one()
    {
        var drafts = New();
        drafts.Up("a", Sent("sent before"));
        Assert.False(drafts.Marked("a"));
        drafts.Edit("a", "sent before!", 12);
        Assert.True(drafts.Marked("a"));
    }

    [Fact]
    public void A_text_put_in_the_box_sets_yours_aside()
    {
        var drafts = New();
        drafts.Edit("a", "what I was writing", 4);
        drafts.Put("a", "! dir", Sent("sent before"));
        Assert.Equal("! dir", drafts.Of("a").Text);
        var id = drafts.Begin("a", "c", "! dir").Id;
        drafts.End("a", id, SendOutcome.Written);
        Assert.Equal("what I was writing", drafts.Of("a").Text);
        drafts.Put("a", "! dir", Sent("sent before"));
        Assert.True(drafts.Down("a", Sent("sent before")));
        Assert.Equal("what I was writing", drafts.Of("a").Text);
    }

    [Fact]
    public void Two_equal_messages_keep_their_own_changes()
    {
        var drafts = New();
        var sent = Sent("again", "again");
        drafts.Up("a", sent);
        drafts.Edit("a", "again, newer", 12);
        drafts.Up("a", sent);
        Assert.Equal("again", drafts.Of("a").Text);
        drafts.Edit("a", "again, older", 12);
        drafts.Down("a", sent);
        Assert.Equal("again, newer", drafts.Of("a").Text);
        drafts.Up("a", sent);
        Assert.Equal("again, older", drafts.Of("a").Text);
    }

    [Fact]
    public void A_text_put_over_a_changed_message_gives_that_back_and_then_yours()
    {
        var drafts = New();
        var sent = Sent("sent before");
        drafts.Edit("a", "mine, with C:\\x\\a.txt", 4);
        drafts.Added("a", ["C:\\x\\a.txt"]);
        drafts.Up("a", sent);
        drafts.Edit("a", "sent before, changed", 5);
        Assert.Empty(drafts.Of("a").Files);
        drafts.Put("a", "! dir", sent);
        Assert.True(drafts.Down("a", sent));
        Assert.Equal(("sent before, changed", 5), (drafts.Of("a").Text, drafts.Of("a").Caret));
        Assert.True(drafts.Down("a", sent));
        Assert.Equal(("mine, with C:\\x\\a.txt", 4), (drafts.Of("a").Text, drafts.Of("a").Caret));
        Assert.Equal(["C:\\x\\a.txt"], drafts.Of("a").Files);
    }

    [Fact]
    public void The_same_words_typed_again_after_the_send_stay()
    {
        var drafts = New();
        drafts.Edit("a", "hello", 5);
        var id = drafts.Begin("a", "c", "hello").Id;
        drafts.Edit("a", "", 0);
        drafts.Edit("a", "hello", 5);
        drafts.End("a", id, SendOutcome.Written);
        Assert.Equal("hello", drafts.Of("a").Text);
    }

    [Fact]
    public void A_write_that_hangs_holds_up_no_other_thread()
    {
        using var held = new ManualResetEventSlim();
        var written = new List<string>();
        var drafts = New((file, text) =>
        {
            if (Path.GetFileName(file) == "a.json") held.Wait();
            lock (written) written.Add(Path.GetFileName(file) + text);
        });
        drafts.Edit("a", "first", 5);
        drafts.WriteDue(all: true);
        drafts.Edit("b", "second", 6);
        drafts.WriteDue(all: true);
        Assert.True(SpinWait.SpinUntil(() => { lock (written) return written.Exists(w => w.StartsWith("b.json") && w.Contains("second")); }, 5000));
        Assert.False(drafts.Flush(TimeSpan.FromMilliseconds(50)));
        held.Set();
        Assert.True(drafts.Flush(TimeSpan.FromSeconds(10)));
    }

    [Fact]
    public void A_write_that_failed_is_told_and_made_again()
    {
        var full = true;
        var told = 0;
        var drafts = New((file, text) =>
        {
            if (full) throw new IOException("the disk is full");
            ChatDrafts.WriteFile(file, text);
        });
        drafts.Changed += (_, _) => Interlocked.Increment(ref told);
        drafts.Edit("a", "keep me", 7);
        Assert.False(drafts.Flush(TimeSpan.FromSeconds(10)));
        Assert.True(drafts.Unsaved("a"));
        Assert.Equal(2, told);
        Assert.InRange(drafts.NextWrite!.Value - now, TimeSpan.FromSeconds(1), TimeSpan.FromSeconds(10));
        full = false;
        now += TimeSpan.FromSeconds(10);
        drafts.WriteDue();
        Assert.Equal("keep me", Restarted(drafts, "a").Of("a").Text);
        Assert.False(drafts.Unsaved("a"));
        Assert.Null(drafts.NextWrite);
    }

    [Theory]
    [InlineData("""{"Waiting":null}""")]
    [InlineData("""{"Text":"x","Walk":{"Aside":null}}""")]
    [InlineData("{ not json")]
    public void What_cannot_be_read_is_kept_beside_what_you_write_next(string there)
    {
        Directory.CreateDirectory(folder);
        File.WriteAllText(Path.Combine(folder, "a.json"), there);
        var drafts = New();
        drafts.Load(_ => true);
        drafts.Edit("a", "new", 3);
        Assert.True(drafts.Flush(TimeSpan.FromSeconds(10)));
        Assert.Equal(there, File.ReadAllText(Path.Combine(folder, "a.unreadable")));
        Assert.Equal("new", Restarted(drafts, "a").Of("a").Text);
        Restarted(drafts);
        Assert.Empty(Directory.GetFiles(folder));
    }

    [Fact]
    public void Another_picture_is_another_message()
    {
        Assert.False(ChatDrafts.Same("see C:\\x\\a.png", "see C:\\x\\b.png"));
        Assert.False(ChatDrafts.Same("see C:\\x\\a.png now", "see [Image #1] later"));
        Assert.True(ChatDrafts.Same("see C:\\x\\a.png now", "see [Image #1] now", 1));
    }

    [Fact]
    public void A_send_that_was_not_written_leaves_the_box()
    {
        var drafts = New();
        drafts.Edit("a", "hello", 5);
        drafts.End("a", drafts.Begin("a", "c", "hello").Id, SendOutcome.NotWritten, "not running");
        var draft = drafts.Of("a");
        Assert.Equal(("hello", WaitingState.NotWritten, "not running"), (draft.Text, draft.Waiting[0].State, draft.Waiting[0].Error));
        Assert.Equal("hello", Restarted(Written(drafts), "a").Of("a").Text);
        // Sent again, with success: the failure is settled.
        drafts.End("a", drafts.Begin("a", "c", "hello").Id, SendOutcome.Written);
        Assert.Equal(("", 1), (drafts.Of("a").Text, drafts.Of("a").Waiting.Count));
    }

    static ChatDrafts Written(ChatDrafts drafts)
    {
        drafts.WriteDue(all: true);
        return drafts;
    }

    [Fact]
    public void What_you_wrote_after_the_send_stays()
    {
        var drafts = New();
        drafts.Edit("a", "hello", 5);
        var id = drafts.Begin("a", "c", "hello").Id;
        drafts.Edit("a", "hello, and more", 15); // the other window
        drafts.End("a", id, SendOutcome.Written);
        Assert.True(drafts.Seen("a", "c", [Shown("u1", now, "hello")]));
        Assert.Equal(("hello, and more", 0), (drafts.Of("a").Text, drafts.Of("a").Waiting.Count));
    }

    [Fact]
    public void A_crash_while_writing_leaves_an_uncertain_message_and_not_a_second_one_in_the_box()
    {
        var drafts = New();
        drafts.Edit("a", "hello", 5);
        drafts.Begin("a", "c", "hello");
        var draft = Restarted(drafts, "a").Of("a");
        Assert.Equal(("", WaitingState.Uncertain, "hello"), (draft.Text, draft.Waiting[0].State, draft.Waiting[0].Text));
    }

    [Fact]
    public void Another_prompt_confirms_nothing()
    {
        var drafts = New();
        drafts.End("a", drafts.Begin("a", "c", "A lost its Enter").Id, SendOutcome.Written);
        Assert.False(drafts.Seen("a", "c", [Shown("u1", now + TimeSpan.FromSeconds(1), "B was typed in the terminal")]));
        now += TimeSpan.FromMinutes(3);
        drafts.Expire();
        Assert.Equal(WaitingState.Uncertain, drafts.Of("a").Waiting[0].State);
        Assert.True(drafts.Holds("a") && drafts.Marked("a"));
        // It did arrive, late.
        Assert.True(drafts.Seen("a", "c", [Shown("u2", now, "A lost its Enter")]));
        Assert.False(drafts.Holds("a"));
    }

    [Fact]
    public void One_record_confirms_one_of_two_equal_messages()
    {
        var drafts = New();
        var before = Shown("u0", now - TimeSpan.FromSeconds(5), "go on");
        drafts.End("a", drafts.Begin("a", "c", "go on").Id, SendOutcome.Written);
        now += TimeSpan.FromSeconds(2);
        var second = drafts.Begin("a", "c", "go on").Id;
        drafts.End("a", second, SendOutcome.Written);
        var record = Shown("u1", now + TimeSpan.FromSeconds(1), "go on");
        Assert.True(drafts.Seen("a", "c", [before, record]));
        Assert.False(drafts.Seen("a", "c", [before, record]));
        drafts = Restarted(Written(drafts), "a");
        Assert.False(drafts.Seen("a", "c", [before, record]));
        Assert.Equal(second, Assert.Single(drafts.Of("a").Waiting).Id);
        // Another conversation of the thread says nothing about it.
        Assert.False(drafts.Seen("a", "other", [Shown("u2", now + TimeSpan.FromSeconds(3), "go on")]));
        Assert.True(drafts.Seen("a", "c", [record, Shown("u3", now + TimeSpan.FromSeconds(3), "go on")]));
    }

    [Fact]
    public void A_message_in_the_clients_queue_waits_on()
    {
        var drafts = New();
        drafts.End("a", drafts.Begin("a", "c", "later").Id, SendOutcome.Written);
        drafts.Seen("a", "c", [], ["later"]);
        now += TimeSpan.FromMinutes(10);
        drafts.Expire();
        Assert.Equal(WaitingState.Queued, drafts.Of("a").Waiting[0].State);
        Assert.True(drafts.Holds("a"));
        Assert.False(drafts.Marked("a"));
    }

    [Theory]
    [InlineData("look at \"C:\\a b\\x.png\" please", "look at [Image #1] please")]
    [InlineData("! dir", "<bash-input>dir</bash-input>")]
    [InlineData("!dir", "<bash-input>dir</bash-input>")]
    [InlineData("/model opus", "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>")]
    [InlineData("a\r\nb ", "a\nb")]
    public void A_record_is_known_by_the_clients_way_of_writing_it(string sent, string recorded) => Assert.True(ChatDrafts.Same(sent, recorded));

    [Fact]
    public void Files_are_forgotten_with_their_path()
    {
        var drafts = New();
        drafts.Edit("a", "see C:\\x\\a.txt and C:\\x\\b.txt", 0);
        drafts.Added("a", ["C:\\x\\a.txt"]);
        Assert.Equal(["C:\\x\\a.txt"], drafts.Of("a").Files);
        drafts.Edit("a", "see C:\\x\\b.txt", 0);
        Assert.Empty(drafts.Of("a").Files);
    }
}
