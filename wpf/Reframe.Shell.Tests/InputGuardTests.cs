using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The user's typing waits while Reframe types a message into the same thread.</summary>
public class InputGuardTests
{
    [Fact]
    public async Task Typing_waits_for_the_hold_and_follows_in_order()
    {
        var sent = new List<string>();
        Func<Task> Send(string s) => () => { lock (sent) sent.Add(s); return Task.CompletedTask; };
        Assert.False(InputGuard.Defer("g1", Send("free")));
        var hold = InputGuard.Hold("g1");
        Assert.True(InputGuard.Defer("g1", Send("a")));
        Assert.True(InputGuard.Defer("g1", Send("b")));
        Assert.False(InputGuard.Defer("other", Send("elsewhere")));
        Assert.Empty(sent);
        hold.Dispose();
        hold.Dispose();
        for (var i = 0; i < 100 && sent.Count < 2; i++) await Task.Delay(20);
        Assert.Equal(["a", "b"], sent);
        Assert.False(InputGuard.Defer("g1", Send("after")));
    }

    [Fact]
    public void A_message_from_the_chat_view_takes_a_free_prompt_only()
    {
        var id = "now-" + Guid.NewGuid().ToString("N");
        using (var taken = InputGuard.TakeNow(id, out var why))
        {
            Assert.NotNull(taken);
            Assert.Equal(InputGuard.Blocked.No, why);
            Assert.Null(InputGuard.TakeNow(id, out why));
            Assert.Equal(InputGuard.Blocked.Busy, why);
        }
        InputGuard.NoteUser(id, "half a thought", DateTimeOffset.Now);
        Assert.Null(InputGuard.TakeNow(id, out var held));
        Assert.Equal(InputGuard.Blocked.Unsent, held);
        InputGuard.NoteUser(id, "\r", DateTimeOffset.Now);
        using var after = InputGuard.TakeNow(id, out held);
        Assert.NotNull(after);
    }

    [Fact]
    public void A_sent_prompt_is_checked_for_a_while()
    {
        var id = "sent-" + Guid.NewGuid().ToString("N");
        var t = DateTimeOffset.Now;
        InputGuard.NoteUser(id, "/rename x", t);
        Assert.DoesNotContain(id, InputGuard.SentSince(t - TimeSpan.FromMinutes(1)));
        InputGuard.NoteUser(id, "\r", t);
        // Seen at every check within the time (an Enter held or a transcript written late), then forgotten.
        Assert.Contains(id, InputGuard.SentSince(t - TimeSpan.FromMinutes(1)));
        Assert.Contains(id, InputGuard.SentSince(t));
        Assert.DoesNotContain(id, InputGuard.SentSince(t + TimeSpan.FromSeconds(1)));
        Assert.DoesNotContain(id, InputGuard.SentSince(t - TimeSpan.FromMinutes(1)));
        // A rename made in Reframe after the Enter: that Enter is no longer checked (it would read the old title).
        InputGuard.NoteUser(id, "/rename y\r", t);
        var state = new AppState();
        state.Sessions[id] = new SessionRecord { Id = id, Name = "A" };
        ShellActions.Rename(state, id, "B");
        Assert.DoesNotContain(id, InputGuard.SentSince(t - TimeSpan.FromMinutes(1)));
        InputGuard.Forget(id);
    }

    [Fact]
    public void Only_an_enter_with_something_to_send_is_a_sent_prompt()
    {
        var id = "sends-" + Guid.NewGuid().ToString("N");
        int sent = 0, maybe = 0;
        void Count(string session)
        {
            if (session == id) sent++;
        }
        void Unsure(string session)
        {
            if (session == id) maybe++;
        }
        InputGuard.Sent += Count;
        InputGuard.MaybeSent += Unsure;
        try
        {
            var t = DateTimeOffset.Now;
            InputGuard.NoteUser(id, "\r", t);
            Assert.DoesNotContain(id, InputGuard.SentSince(t));
            InputGuard.NoteUser(id, "go on\r", t);
            InputGuard.NoteUser(id, "\u001b[200~pasted\u001b[201~\r", t);
            Assert.Equal((2, 0), (sent, maybe));
            InputGuard.NoteUser(id, "\r", t + TimeSpan.FromSeconds(5));
            Assert.Equal((2, 0), (sent, maybe));
            Assert.DoesNotContain(id, InputGuard.SentSince(t + TimeSpan.FromSeconds(1)));
            // What these keys leave in the prompt is not known: the history (Up; Up and Down), a deletion of all, of nothing
            // or of what is before the cursor, an image, and a prompt from before the shell's restart.
            string[] keys = ["\u001b[A", "\u001b[A\u001b[B", "x\u007f", "x\u001b[3~", "go\u001b[D\u0015", PasteText.ImagePasteKey(windows: true)];
            foreach (var key in keys) InputGuard.NoteUser(id, key + "\r", t);
            Assert.Equal((2, keys.Length), (sent, maybe));
            Assert.Contains(id, InputGuard.SentSince(t));
            InputGuard.Restore(id);
            InputGuard.NoteUser(id, "\r", t);
            Assert.Equal((2, keys.Length + 1), (sent, maybe));
        }
        finally
        {
            InputGuard.Sent -= Count;
            InputGuard.MaybeSent -= Unsure;
            InputGuard.Forget(id);
        }
    }

    [Fact]
    public void The_terminals_answers_to_the_programs_queries_are_not_the_user_writing()
    {
        var t = DateTimeOffset.Now;
        // agy's start: the background colour (OSC 11, ended by ST and by BEL), the version (DCS), device attributes,
        // the cursor's position, a mode report and the keyboard protocol.
        InputGuard.NoteUser("r1", "\u001b]11;rgb:0c0c/0c0c/0c0c\u001b\\", t);
        InputGuard.NoteUser("r1", "\u001b]10;rgb:cccc/cccc/cccc\u0007\u001bP>|Terminal 1.0\u001b\\", t);
        InputGuard.NoteUser("r1", "\u001b[?61;6;7;22;23;24;28;32;42c\u001b[>0;10;1c\u001b[12;1R\u001b[?2026;2$y\u001b[?0u\u001b[0n", t);
        Assert.False(InputGuard.UserOwns("r1", t));
        // A key typed with the answers still counts; Alt+] alone (no string end) is a key.
        InputGuard.NoteUser("r1", "\u001b[?0ux", t);
        Assert.True(InputGuard.UserOwns("r1", t + InputGuard.Quiet + TimeSpan.FromSeconds(1)));
        InputGuard.Forget("r1");
        InputGuard.NoteUser("r1", "\u001b]", t);
        Assert.True(InputGuard.UserOwns("r1", t));
        InputGuard.Forget("r1");
    }

    [Fact]
    public void Letting_messages_in_frees_the_prompt_and_keeps_when_the_user_last_typed()
    {
        var t = DateTimeOffset.Now;
        InputGuard.NoteUser("l1", "\u001b[A", t);
        Assert.True(InputGuard.UserOwns("l1", t + InputGuard.Quiet + TimeSpan.FromSeconds(1)));
        InputGuard.ReleaseDraft("l1");
        Assert.False(InputGuard.UserOwns("l1", t));
        InputGuard.NoteUser("l1", "x", t);
        Assert.True(InputGuard.UserOwns("l1", t));
        InputGuard.ReleaseDraft("l1");
        Assert.Equal(t, InputGuard.LastUserKey("l1"));
        // Seen empty on screen, but the user has typed since: still theirs.
        InputGuard.NoteUser("l1", "y", t + TimeSpan.FromSeconds(1));
        Assert.False(InputGuard.ReleaseDraft("l1", t));
        Assert.True(InputGuard.UserOwns("l1", t + TimeSpan.FromHours(1)));
        Assert.True(InputGuard.ReleaseDraft("l1", t + TimeSpan.FromSeconds(1)));
        Assert.False(InputGuard.UserOwns("l1", t + TimeSpan.FromSeconds(1)));
        InputGuard.Forget("l1");
    }

    [Fact]
    public void The_user_owns_the_prompt_from_the_first_key_until_it_is_sent_or_cleared()
    {
        var t = DateTimeOffset.Now;
        var later = t + InputGuard.Quiet + TimeSpan.FromSeconds(1);
        Assert.False(InputGuard.UserOwns("d1", t));
        InputGuard.NoteUser("d1", "hel", t);
        Assert.True(InputGuard.UserOwns("d1", later));
        InputGuard.NoteUser("d1", "lo\r", t);
        Assert.True(InputGuard.UserOwns("d1", t));      // just typed
        Assert.False(InputGuard.UserOwns("d1", later)); // sent

        InputGuard.NoteUser("d1", "ab\u007f\u007f", t);
        Assert.False(InputGuard.UserOwns("d1", later)); // deleted again
        InputGuard.NoteUser("d1", "\u001b[200~pasted\u001b[201~", t);
        Assert.True(InputGuard.UserOwns("d1", later));
        InputGuard.NoteUser("d1", "\u0003", t);
        Assert.False(InputGuard.UserOwns("d1", later)); // Ctrl+C cleared it

        // The history's arrows bring an old prompt: owned until it is sent or cleared.
        InputGuard.NoteUser("d1", "\u001b[A", t);
        Assert.True(InputGuard.UserOwns("d1", later));
        InputGuard.Forget("d1");
        Assert.False(InputGuard.UserOwns("d1", t));

        // Mouse and focus reports are not writing.
        InputGuard.NoteUser("d2", "\u001b[<0;10;5M\u001b[I\u001b[O", t);
        Assert.False(InputGuard.UserOwns("d2", t));
    }

    [Fact]
    public async Task Reframes_messages_queue_until_the_user_sends_their_prompt()
    {
        InputGuard.NoteUser("q1", "half a thou", DateTimeOffset.Now - InputGuard.Quiet);
        Assert.False(InputGuard.Free("q1"));
        var first = InputGuard.TakeAsync("q1");
        var second = InputGuard.TakeAsync("q1");
        await Task.Delay(100);
        Assert.False(first.IsCompleted);
        InputGuard.NoteUser("q1", "ght\r", DateTimeOffset.Now - InputGuard.Quiet);
        var one = await first.WaitAsync(TimeSpan.FromSeconds(5));
        // One at a time: the second waits for the first to be typed in.
        await Task.Delay(100);
        Assert.False(second.IsCompleted);
        // The user's keys meanwhile wait for the message.
        Assert.True(InputGuard.Defer("q1", () => Task.CompletedTask));
        // Another message being typed in: not free either.
        Assert.False(InputGuard.Free("q1"));
        one.Dispose();
        (await second.WaitAsync(TimeSpan.FromSeconds(5))).Dispose();
        Assert.True(InputGuard.Free("q1"));
    }

    [Fact]
    public async Task Overlapping_holds_release_together()
    {
        var sent = new List<string>();
        var one = InputGuard.Hold("g2");
        var two = InputGuard.Hold("g2");
        Assert.True(InputGuard.Defer("g2", () => { lock (sent) sent.Add("x"); return Task.CompletedTask; }));
        one.Dispose();
        await Task.Delay(100);
        Assert.Empty(sent);
        two.Dispose();
        for (var i = 0; i < 100 && sent.Count < 1; i++) await Task.Delay(20);
        Assert.Equal(["x"], sent);
    }
}
