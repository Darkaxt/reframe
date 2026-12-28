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

    static QueuedMessage Queued(string text, DateTimeOffset at) => new(text, at.ToString("o"));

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
    public void The_first_text_of_yours_is_told_and_browsing_what_was_sent_is_not()
    {
        var drafts = New();
        var wrote = 0;
        drafts.Wrote += id => wrote += id == "a" ? 1 : 0;
        SentMessage[] sent = [new("k1", "sent before")];
        Assert.True(drafts.Up("a", sent));
        Assert.True(drafts.Down("a", sent));
        drafts.Edit("a", "", 0);
        drafts.Edit("a", "  ", 2);
        Assert.Equal(0, wrote);
        drafts.Edit("a", "one", 3);
        Assert.Equal(1, wrote);
        // Erased again: it was written all the same.
        drafts.Edit("a", "", 0);
        Assert.False(drafts.Holds("a"));
        Assert.Equal(2, wrote);
        drafts.Put("a", "put in by a button");
        Assert.Equal(3, wrote);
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
    public void The_draft_of_the_last_thread_goes_as_it_is_deleted()
    {
        Directory.CreateDirectory(folder);
        File.WriteAllText(Path.Combine(folder, "b.json"), "{ not json");
        var drafts = New();
        drafts.Load(_ => true);
        drafts.Keep(["a", "b"]);
        drafts.Edit("a", "one", 3);
        drafts.Keep([]);
        Assert.True(drafts.Flush(TimeSpan.FromSeconds(10)));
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

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Texts_put_over_changed_messages_come_back_the_same_way(bool restart)
    {
        var sent = Sent("older", "newest");
        ChatDrafts Again(ChatDrafts d) => restart ? Restarted(Written(d), "a") : d;
        void Step(ChatDrafts d, Func<string, IReadOnlyList<SentMessage>, string, bool> step, string text)
        {
            Assert.True(step("a", sent, "c"));
            Assert.Equal(text, d.Of("a").Text);
        }
        var drafts = New();
        drafts.Edit("a", "mine", 4);
        Step(drafts, drafts.Up, "newest");
        drafts.Edit("a", "newest, changed", 6);
        drafts.Put("a", "first put", sent, mine: true, "c");
        drafts.Put("a", "second put", sent, conversation: "c");
        drafts = Again(drafts);
        Step(drafts, drafts.Down, "first put");
        drafts = Again(drafts);
        Step(drafts, drafts.Down, "newest, changed");
        Step(drafts, drafts.Up, "first put");
        Step(drafts, drafts.Up, "older");
        Step(drafts, drafts.Down, "first put");
        // It is sent: what it was put over is in the box again.
        drafts = Again(drafts);
        drafts.End("a", drafts.Begin("a", "c", "first put").Id, SendOutcome.Written);
        Assert.Equal(("newest, changed", 6), (drafts.Of("a").Text, drafts.Of("a").Caret));
        drafts = Again(drafts);
        Step(drafts, drafts.Down, "mine");
        Step(drafts, drafts.Up, "newest, changed");
        Step(drafts, drafts.Up, "older");
        Assert.False(drafts.Up("a", sent, "c"));
    }

    [Fact]
    public void A_text_put_over_a_message_that_is_not_loaded_any_more_gives_it_back()
    {
        var drafts = New();
        drafts.Edit("a", "mine", 4);
        drafts.Up("a", Sent("long ago"), "c");
        drafts.Edit("a", "long ago, changed", 0);
        drafts.Put("a", "! dir", Sent("long ago"), conversation: "c");
        drafts = Restarted(Written(drafts), "a");
        IReadOnlyList<SentMessage> now = [new("later", "said since")];
        foreach (var text in new[] { "long ago, changed", "said since", "mine" })
        {
            Assert.True(drafts.Down("a", now, "c"));
            Assert.Equal(text, drafts.Of("a").Text);
        }
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Another_conversation_recalls_its_own_messages_and_keeps_what_you_changed(bool restart)
    {
        var (first, second) = (Sent("one", "two"), (IReadOnlyList<SentMessage>)[new("z", "of the second")]);
        var drafts = New();
        drafts.Edit("a", "mine", 4);
        drafts.Up("a", first, "c");
        drafts.Edit("a", "two, changed", 3);
        drafts.Up("a", first, "c");
        Assert.Equal("one", drafts.Of("a").Text);
        if (restart) drafts = Restarted(Written(drafts), "a");
        // Only recalled, it gives way; the changed one and yours stay.
        Assert.True(drafts.Up("a", second, "d"));
        Assert.Equal("two, changed", drafts.Of("a").Text);
        Assert.True(drafts.Up("a", second, "d"));
        Assert.Equal("of the second", drafts.Of("a").Text);
        Assert.False(drafts.Up("a", second, "d"));
        drafts.Down("a", second, "d");
        drafts.Down("a", second, "d");
        Assert.Equal("mine", drafts.Of("a").Text);
        // The changed one is in the box as the conversation changes.
        drafts.Up("a", second, "d");
        drafts.Up("a", second, "d");
        drafts.Edit("a", "of the second, changed", 2);
        Assert.True(drafts.Down("a", first, "e"));
        Assert.True(drafts.Of("a").Unsent);
        var seen = new HashSet<string> { drafts.Of("a").Text };
        while (drafts.Up("a", first, "e")) seen.Add(drafts.Of("a").Text);
        while (drafts.Down("a", first, "e")) seen.Add(drafts.Of("a").Text);
        Assert.Equal(new HashSet<string> { "mine", "one", "two", "two, changed", "of the second, changed" }, seen);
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
        Assert.True(drafts.Written().Wait(TimeSpan.FromSeconds(10)));
        var again = New();
        // Its session's prompt may hold it.
        Assert.Equal(["a"], again.Load(_ => true));
        var draft = again.Of("a");
        Assert.Equal(("", WaitingState.Uncertain, "hello"), (draft.Text, draft.Waiting[0].State, draft.Waiting[0].Text));
    }

    [Fact]
    public void A_send_that_was_refused_was_not_sent_whatever_was_seen_meanwhile()
    {
        var drafts = New();
        drafts.Edit("a", "go on", 5);
        var id = drafts.Begin("a", "c", "go on").Id;
        // An equal one of before, from the terminal: this one has not left yet.
        Assert.False(drafts.Seen("a", "c", [Shown("u1", now, "go on")], [Queued("go on", now)]));
        drafts.End("a", id, SendOutcome.NotWritten, "not running");
        Assert.Equal(("go on", WaitingState.NotWritten), (drafts.Of("a").Text, drafts.Of("a").Waiting[0].State));
        Assert.Equal("go on", Restarted(Written(drafts), "a").Of("a").Text);
        // It goes to the conversation the thread has as it is written.
        id = drafts.Begin("a", "c", "go on").Id;
        drafts.Dispatch("a", id, "d");
        Assert.False(drafts.Seen("a", "c", [Shown("u2", now, "go on")]));
        Assert.True(drafts.Seen("a", "d", [Shown("u3", now, "go on")], [Queued("go on", now)]));
        drafts.End("a", id, SendOutcome.Written);
        Assert.Equal(("", 0), (drafts.Of("a").Text, drafts.Of("a").Waiting.Count));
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
    public void Nothing_from_before_a_message_left_shows_that_it_arrived()
    {
        var drafts = New();
        var id = drafts.Begin("a", "c", "go on").Id;
        now += TimeSpan.FromSeconds(1);
        // Typed in the terminal while this one was still being saved, and one that waits in the client's queue.
        var before = Shown("u1", now, "go on");
        var queued = Queued("go on", now);
        now += TimeSpan.FromSeconds(1);
        drafts.Dispatch("a", id, "c");
        drafts.End("a", id, SendOutcome.Uncertain);
        Assert.False(drafts.Seen("a", "c", [before], [queued, new("go on", null)]));
        Assert.Equal(WaitingState.Uncertain, drafts.Of("a").Waiting[0].State);
        // The same after a restart.
        drafts = Restarted(Written(drafts), "a");
        Assert.False(drafts.Seen("a", "c", [before], [queued]));
        Assert.True(drafts.Seen("a", "c", [before], [queued, Queued("go on", now)]));
        Assert.Equal(WaitingState.Queued, drafts.Of("a").Waiting[0].State);
        Assert.True(drafts.Seen("a", "c", [before, Shown("u2", now, "go on")]));
        Assert.Empty(drafts.Of("a").Waiting);
    }

    [Fact]
    public void A_conversation_that_gets_its_name_keeps_your_texts_and_no_recalled_message()
    {
        var drafts = New();
        drafts.Edit("a", "mine", 4);
        drafts.Put("a", "a text put in the box", [], conversation: "c");
        drafts.Moved("a", "c", "d");
        drafts.In("a", "d");
        Assert.Equal("a text put in the box", drafts.Of("a").Text);
        Assert.True(drafts.Down("a", [], "d"));
        Assert.Equal("mine", drafts.Of("a").Text);
        // One with messages was begun, also when its file is gone.
        Assert.True(drafts.Up("a", Sent("of d"), "d"));
        drafts.Moved("a", "d", "e");
        Assert.True(drafts.In("a", "e"));
        Assert.Equal("mine", drafts.Of("a").Text);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void After_a_crash_a_message_that_had_not_left_is_not_taken_for_an_older_one(bool left)
    {
        var drafts = New();
        var id = drafts.Begin("a", "c", "go on").Id;
        now += TimeSpan.FromSeconds(1);
        if (left) drafts.Dispatch("a", id, "c");
        var record = Shown("u1", now, "go on");
        now += TimeSpan.FromSeconds(5);
        var again = Restarted(drafts, "a");
        Assert.Equal(left, again.Seen("a", "c", [record]));
        Assert.Equal(left ? 0 : 1, again.Of("a").Waiting.Count);
    }

    [Fact]
    public void A_message_in_the_clients_queue_waits_on()
    {
        var drafts = New();
        drafts.End("a", drafts.Begin("a", "c", "later").Id, SendOutcome.Written);
        drafts.Seen("a", "c", [], [Queued("later", now)]);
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
