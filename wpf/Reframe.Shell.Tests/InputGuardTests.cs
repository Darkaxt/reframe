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
        await InputGuard.WrittenAsync(TimeSpan.FromSeconds(10));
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
            string[] keys = ["\u001b[A", "\u001b[A\u001b[B", "x\u007f", "x\u007f\u001b[3~", "go\u001b[D\u0015", PasteText.ImagePasteKey(windows: true)];
            foreach (var key in keys) InputGuard.NoteUser(id, key + "\r", t);
            Assert.Equal((2, keys.Length), (sent, maybe));
            Assert.Contains(id, InputGuard.SentSince(t));
            InputGuard.Restore(id);
            InputGuard.NoteUser(id, "\r", t);
            Assert.Equal((2, keys.Length + 1), (sent, maybe));
            // A typing error corrected at the end, with text left: sent for certain.
            InputGuard.NoteUser(id, "go om\u007fn\r", t);
            Assert.Equal((3, keys.Length + 1), (sent, maybe));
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

    [Theory]
    // The control's answers at each start of a client, then every other answer it can give, whole and in two parts.
    [InlineData("\u001b[?61;4;6;7;14;21;22;23;24;28;32;42;52c")]
    [InlineData("\u001b[?0u")]
    [InlineData("\u001b[I")]
    [InlineData("\u001b[O")]
    [InlineData("\u001b[>0;10;1c")]
    [InlineData("\u001b[0n")]
    [InlineData("\u001b[1;1R")]
    [InlineData("\u001b[?1;1;1R")]
    [InlineData("\u001b[4;2$y")]
    [InlineData("\u001b[?2026;2$y")]
    [InlineData("\u001b[4;500;800t")]
    [InlineData("\u001b[2;1;1;128;128;1;0x")]
    [InlineData("\u001b]11;rgb:0c0c/0c0c/0c0c\u001b\\")]
    [InlineData("\u001bP1$r0m\u001b\\")]
    [InlineData("\u001bP!|00000000\u001b\\")]
    public void A_terminal_report_leaves_no_key_and_nothing_written(string report)
    {
        var t = DateTimeOffset.Now;
        InputGuard.NoteUser("rep", report, t);
        Assert.Null(InputGuard.LastUserKey("rep"));
        Assert.False(InputGuard.UserWrote("rep"));
        InputGuard.Forget("rep");
        // An ESC alone is a key, but its report's rest is not text; cut later, it is no key either.
        for (var cut = 1; cut < report.Length; cut++)
        {
            // Alt+[ and then an I or O typed look the same.
            if (cut == 2 && report.Length == 3) continue;
            InputGuard.NoteUser("rep", report[..cut], t);
            InputGuard.NoteUser("rep", report[cut..], t);
            Assert.False(InputGuard.UserWrote("rep"), $"cut at {cut}");
            if (cut > 2) Assert.Null(InputGuard.LastUserKey("rep"));
            // What is typed after it counts.
            InputGuard.NoteUser("rep", "x", t);
            Assert.True(InputGuard.UserWrote("rep"), $"typed after a cut at {cut}");
            InputGuard.Forget("rep");
        }
    }

    [Fact]
    public void Only_text_typed_or_pasted_is_the_user_writing()
    {
        // Keys that write nothing, plain, in the client's keyboard mode and as the console's own key events (Shift down
        // and up, a letter coming up).
        foreach (var key in new[] { "\u001b", "\u001b[A", "\u001b[27u", "\u001b[57419u", "\u001b[99;5u", "\u001b[Z", "\t", "\u007f", "\u0003", "\r",
            "\u001b[200~\u001b[201~", "\u001b[16;42;0;1;16;1_", "\u001b[16;42;0;0;0;1_", "\u001b[65;30;97;0;0;1_" })
        {
            InputGuard.NoteUser("w1", key);
            Assert.False(InputGuard.UserWrote("w1"), key.Replace("\u001b", "ESC"));
            Assert.NotNull(InputGuard.LastUserKey("w1"));
            InputGuard.Forget("w1");
        }
        foreach (var text in new[] { "a", "\u001b[200~pasted\u001b[201~", "\u001b\r", "\u001bv", "\u001b[65;30;97;1;0;1_", "go on\r" })
        {
            InputGuard.NoteUser("w1", text);
            Assert.True(InputGuard.UserWrote("w1"), text.Replace("\u001b", "ESC"));
            // Deleted again, or let go: it was written all the same, until the process ends.
            InputGuard.NoteUser("w1", "\u0003");
            InputGuard.ReleaseDraft("w1");
            Assert.True(InputGuard.UserWrote("w1"));
            InputGuard.Forget("w1");
            Assert.False(InputGuard.UserWrote("w1"));
        }
        // Escape, then text typed key by key.
        InputGuard.NoteUser("w1", "\u001b");
        InputGuard.NoteUser("w1", "[");
        Assert.True(InputGuard.UserWrote("w1"));
        InputGuard.Forget("w1");
    }

    [Theory]
    // Observed in the client: Ctrl+U clears the cursor's row on the screen up to the cursor.
    [InlineData("one", true)]
    [InlineData("typo\u007f\u007fed", true)]             // corrected at its end
    [InlineData("one\u001b[Z", true)]                   // the client's mode changed
    [InlineData("\u001b[Done", true)]                   // an arrow in the empty prompt
    [InlineData("one\u001b\r\u007f\u007f\u007f\u007ftwo", true)] // two rows, all deleted, one anew
    [InlineData("\u001b[200~pasted\u001b[201~", true)]
    [InlineData("one\u001b\rtwo", false)]              // Shift+Enter (as Reframe types it) and Alt+Enter
    [InlineData("one\u001b[13;2utwo", false)]
    [InlineData("one\ntwo", false)]                    // Ctrl+Enter, Ctrl+J
    [InlineData("one\u001b[13;5utwo", false)]
    [InlineData("one\\\rtwo", false)]                 // a backslash and Enter
    [InlineData("one\\\u001b[57414utwo", false)]
    [InlineData("\u001b[200~one\rtwo\u001b[201~", false)]
    [InlineData("one\u001b[D", false)]                  // the cursor moved: what is after it stays
    [InlineData("one\u001b[1~", false)]
    [InlineData("one\u0001", false)]
    [InlineData("one\u001bb", false)]
    [InlineData("\u001b[A", false)]                     // the history
    [InlineData("\u0010", false)]
    [InlineData("\u001b[112;5u", false)]
    [InlineData("\uac00\uac00", false)]                // two columns each
    public void Ctrl_U_frees_the_prompt_only_when_nothing_can_be_left(string typed, bool free)
    {
        foreach (var ctrlU in new[] { "\u0015", "\u001b[117;5u" })
        {
            InputGuard.NoteUser("u1", typed);
            InputGuard.NoteUser("u1", ctrlU);
            Assert.Equal(free, !InputGuard.Unsent().Contains("u1"));
            // Pressed again it is still not known; Ctrl+C clears all of it.
            InputGuard.NoteUser("u1", ctrlU);
            Assert.Equal(free, !InputGuard.Unsent().Contains("u1"));
            InputGuard.NoteUser("u1", "\u0003");
            Assert.DoesNotContain("u1", InputGuard.Unsent());
            // Nothing of it is remembered for the next text.
            InputGuard.NoteUser("u1", "new" + ctrlU);
            Assert.DoesNotContain("u1", InputGuard.Unsent());
            InputGuard.Forget("u1");
            InputGuard.ForgetSent("u1");
        }
    }

    [Theory]
    [InlineData("ab\u007f\u007f", true)]                 // from the end: all of it
    [InlineData("ab\u007f\u007f\u007f", true)]
    [InlineData("ab\u007f", false)]
    [InlineData("abcd\u001b[D\u001b[D\u007f\u007f\u007f\u007f", false)]    // from the middle: "cd" is left
    [InlineData("ab\u001b[3~\u001b[3~", false)]          // Delete at the end removes nothing
    [InlineData("ab\u001b[57426u\u001b[57426u", false)]
    [InlineData("ab\u001b[3~\u007f\u007f", true)]
    [InlineData("ab\u001b[H\u001b[3~\u001b[3~", false)]  // Home, then Delete: empty, but only the screen tells
    [InlineData("/r\t\u007f\u007f", false)]              // completed: more text than was typed
    [InlineData("\u001b[A\u007f\u007f", false)]          // an old prompt
    [InlineData("ab cd\b\u007f\u007f\u007f", false)]     // Ctrl+Backspace took a word: counted too high, never too low
    [InlineData("\u001b[3~\u007f", true)]
    public void A_deletion_frees_the_prompt_only_when_nothing_can_be_left(string keys, bool free)
    {
        InputGuard.NoteUser("x1", keys);
        Assert.Equal(free, !InputGuard.Unsent().Contains("x1"));
        InputGuard.Forget("x1");
    }

    [Fact]
    public void Ctrl_U_on_a_line_that_may_wrap_or_was_restored_leaves_it_unsent()
    {
        // A row of 100 columns; a width that is not known.
        foreach (var (length, columns, free) in new[] { (92, 100, true), (93, 100, false), (93, 200, true), (1, 0, false) })
        {
            InputGuard.NoteUser("u2", new string('x', length), columns);
            InputGuard.NoteUser("u2", "\u0015", columns);
            Assert.Equal(free, !InputGuard.Unsent().Contains("u2"));
            InputGuard.Forget("u2");
        }
        InputGuard.Restore("u2");
        InputGuard.NoteUser("u2", "\u0015");
        Assert.Contains("u2", InputGuard.Unsent());
        // The screen seen empty since that key frees it.
        Assert.True(InputGuard.ReleaseDraft("u2", InputGuard.LastUserKey("u2")));
        Assert.DoesNotContain("u2", InputGuard.Unsent());
        InputGuard.Forget("u2");
    }

    [Fact]
    public void What_was_cleared_and_brought_back_is_unsent_and_a_backslash_with_Enter_sends_nothing_for_sure()
    {
        // Ctrl+Y, Ctrl+_ (also in the client's keyboard mode).
        foreach (var back in new[] { "\u0019", "\u001f", "\u001b[121;5u", "\u001b[95;5u" })
        {
            InputGuard.NoteUser("u3", "one\u0015");
            Assert.DoesNotContain("u3", InputGuard.Unsent());
            InputGuard.NoteUser("u3", back);
            Assert.Contains("u3", InputGuard.Unsent());
            InputGuard.Forget("u3");
        }
        var (sent, maybe) = (0, 0);
        void Sent(string id) { if (id == "u3") sent++; }
        void Maybe(string id) { if (id == "u3") maybe++; }
        InputGuard.Sent += Sent;
        InputGuard.MaybeSent += Maybe;
        try
        {
            InputGuard.NoteUser("u3", "one\\\r");
            Assert.Equal((0, 1), (sent, maybe));
            Assert.Contains("u3", InputGuard.Unsent());
            InputGuard.NoteUser("u3", "two\r");
            Assert.Equal((0, 2), (sent, maybe));
            Assert.DoesNotContain("u3", InputGuard.Unsent());
        }
        finally
        {
            InputGuard.Sent -= Sent;
            InputGuard.MaybeSent -= Maybe;
            InputGuard.Forget("u3");
            InputGuard.ForgetSent("u3");
        }
    }

    [Theory]
    // Measured on the released terminal control with the client's keyboard mode (ESC[>5u) on and off. A repeat sends the same
    // again, a key coming up nothing. Letters (also with AltGr), Enter, Backspace, Delete, Up and Down are the same in both.
    // Without the mode the control sends Enter for Shift+Enter, but Reframe types the new line for it.
    [InlineData("Ctrl+C", "\u001b[99;5u", "\u0003")]
    [InlineData("Ctrl+U", "\u001b[117;5u", "\u0015")]
    [InlineData("Ctrl+W", "\u001b[119;5u", "\u0017")]
    [InlineData("Ctrl+V", "\u001b[118;5u", "\u0016")]
    [InlineData("Ctrl+Shift+V", "\u001b[118:86;6u", "\u0016")]
    [InlineData("Alt+V", "\u001b[118;3u", "\u001bv")]
    [InlineData("Alt+Shift+V", "\u001b[118:86;4u", "\u001bV")]
    [InlineData("Shift+Backspace", "\u001b[127;2u", "\u007f")]
    [InlineData("Ctrl+Backspace", "\u001b[127;5u", "\b")]
    [InlineData("Alt+Backspace", "\u001b[127;3u", "\u001b\u007f")]
    [InlineData("Shift+Enter", "\u001b[13;2u", "\u001b\r")]
    [InlineData("Ctrl+Enter", "\u001b[13;5u", "\n")]
    [InlineData("Alt+Enter", "\u001b[13;3u", "\u001b\r")]
    [InlineData("Esc", "\u001b[27u", "\u001b")]
    [InlineData("Shift+Tab", "\u001b[9;2u", "\u001b[Z")]
    [InlineData("Tab", "\u001b[9u", "\t")]
    [InlineData("Alt+F", "\u001b[102;3u", "\u001bf")]
    [InlineData("Numpad Right", "\u001b[57418u", "\u001b[C")]
    [InlineData("Numpad Ctrl+Right", "\u001b[57418;5u", "\u001b[1;5C")]
    [InlineData("Alt+B", "\u001b[98;3u", "\u001bb")]
    [InlineData("Ctrl+J", "\u001b[106;5u", "\n")]
    [InlineData("Ctrl+M", "\u001b[109;5u", "\r")]
    [InlineData("Ctrl+H", "\u001b[104;5u", "\b")]
    [InlineData("Ctrl+P", "\u001b[112;5u", "\u0010")]
    [InlineData("Numpad Enter", "\u001b[57414u", "\r")]
    [InlineData("Numpad Alt+Enter", "\u001b[57414;3u", "\u001b\r")]
    [InlineData("Numpad Ctrl+Enter", "\u001b[57414;5u", "\n")]
    [InlineData("Numpad Up", "\u001b[57419u", "\u001b[A")]
    [InlineData("Numpad Down", "\u001b[57420u", "\u001b[B")]
    [InlineData("Numpad Delete", "\u001b[57426u", "\u001b[3~")]
    [InlineData("Numpad 0", "\u001b[57399::57425u", "0")]
    [InlineData("Numpad 1", "\u001b[57400::57424u", "1")]
    [InlineData("Numpad 9", "\u001b[57408::57421u", "9")]
    [InlineData("Numpad .", "\u001b[57409::57426u", ".")]
    [InlineData("Numpad /", "\u001b[57410::47u", "/")]
    [InlineData("Numpad *", "\u001b[57411u", "*")]
    [InlineData("Numpad -", "\u001b[57412u", "-")]
    [InlineData("Numpad +", "\u001b[57413u", "+")]
    public void A_key_means_the_same_in_the_clients_keyboard_mode(string key, string sequence, string plain)
    {
        Assert.True(Effects(plain) == Effects(sequence), $"{key}: {Effects(plain)} but {Effects(sequence)}");
    }

    /// <summary>All that a key does to a prompt: an empty one and one holding text, each also after the key's repeat, after
    /// some deletions and after Enter.</summary>
    static string Effects(string key)
    {
        const string id = "effects";
        var seen = new System.Text.StringBuilder();
        void Sent(string s) { if (s == id) seen.Append(" sent"); }
        void Maybe(string s) { if (s == id) seen.Append(" maybe"); }
        InputGuard.Sent += Sent;
        InputGuard.MaybeSent += Maybe;
        try
        {
            foreach (var before in new[] { "", "ab" })
                foreach (var after in new[] { "", key, "\u0015", "\u007f", "\u007f\u007f", "\u007f\u007f\u007f", "\r" })
                {
                    if (before.Length > 0) InputGuard.NoteUser(id, before);
                    InputGuard.NoteUser(id, key);
                    if (after.Length > 0) InputGuard.NoteUser(id, after);
                    seen.Append(InputGuard.Unsent().Contains(id) ? " unsent" : " free").Append(InputGuard.UserWrote(id) ? "+wrote;" : ";");
                    InputGuard.Forget(id);
                }
        }
        finally
        {
            InputGuard.Sent -= Sent;
            InputGuard.MaybeSent -= Maybe;
            InputGuard.ForgetSent(id);
        }
        return seen.ToString();
    }

    [Fact]
    public void In_the_clients_keyboard_mode_a_cleared_prompt_is_free_and_the_numpad_writes_and_sends()
    {
        foreach (var clear in new[] { "\u001b[99;5u", "\u001b[117;5u" })
        {
            InputGuard.NoteUser("k1", "half a thought" + clear);
            Assert.DoesNotContain("k1", InputGuard.Unsent());
            InputGuard.Forget("k1");
        }
        var sent = 0;
        void Count(string id) { if (id == "k1") sent++; }
        InputGuard.Sent += Count;
        try
        {
            InputGuard.NoteUser("k1", "\u001b[57400::57424u");
            Assert.True(InputGuard.UserWrote("k1"));
            Assert.Contains("k1", InputGuard.Unsent());
            InputGuard.NoteUser("k1", "\u001b[57414u");
            Assert.Equal(1, sent);
            Assert.DoesNotContain("k1", InputGuard.Unsent());
        }
        finally
        {
            InputGuard.Sent -= Count;
            InputGuard.Forget("k1");
            InputGuard.ForgetSent("k1");
        }
    }

    [Theory]
    [InlineData("one\\x\u007f\r", false)]                  // deleted down to the backslash
    [InlineData("one\\xyz\u007f\u007f\u007f\r", false)]
    [InlineData("one\\\ud83d\ude00\u007f\r", false)]     // an emoji
    [InlineData("one\\word\u0017\r", false)]                // Ctrl+W, Alt+Backspace, Ctrl+Backspace
    [InlineData("one\\word\u001b\u007f\r", false)]
    [InlineData("one\\word\u001b[127;3u\r", false)]
    [InlineData("one\\word\u001b[127;5u\r", false)]
    [InlineData("one\\\n\u007f\r", false)]                 // a new line, deleted
    [InlineData("\u001b[200~C:\\x\u001b[201~\u007f\r", false)]
    [InlineData("one\\\u007f\r", true)]                    // the backslash itself deleted
    [InlineData("one\\x\r", true)]
    [InlineData("onex\u007f\r", true)]
    [InlineData("one\\\u0003two\u007f\r", true)]
    [InlineData("\u001b[A\u007f\r", true)]                 // an old prompt: what it ends in is not known
    [InlineData("one\\\rtwo\r", true)]
    [InlineData("one\\x\u001b[D\u001b[3~\r", false)]     // Left, Delete: the backslash is before the cursor
    [InlineData("C:\\x\\y\u001b[D\u001b[Dz\r", false)]     // a path edited in the middle
    [InlineData("one\\\u001b\u001b\r", false)]           // Esc twice may have cleared it
    [InlineData("one two\u001b[D\u001b[D\u001b[3~x\r", true)] // never a backslash
    [InlineData("one two\u0017\u001b[H\u007f\r", true)]
    public void A_deletion_that_leaves_a_backslash_at_the_end_keeps_the_prompt_after_Enter(string keys, bool free)
    {
        InputGuard.NoteUser("b1", keys);
        Assert.Equal(!free, InputGuard.Unsent().Contains("b1"));
        InputGuard.Forget("b1");
        InputGuard.ForgetSent("b1");
    }

    [Fact]
    public void A_backslash_far_before_the_deleted_text_is_not_forgotten()
    {
        InputGuard.NoteUser("b2", "one\\" + new string('x', 100) + new string('\u007f', 100) + "\r");
        Assert.Contains("b2", InputGuard.Unsent());
        InputGuard.Forget("b2");
        // Within what is kept, and without one: known.
        InputGuard.NoteUser("b2", "one\\" + new string('x', 100) + new string('\u007f', 50) + "\r");
        Assert.DoesNotContain("b2", InputGuard.Unsent());
        InputGuard.NoteUser("b2", "one" + new string('x', 200) + new string('\u007f', 150) + "\r");
        Assert.DoesNotContain("b2", InputGuard.Unsent());
        InputGuard.Forget("b2");
        InputGuard.ForgetSent("b2");
    }

    [Theory]
    // Observed in the client: these take the suggested prompt over in an empty prompt, and do nothing without one.
    [InlineData("\t", true)]
    [InlineData("\u001b[C", true)]
    [InlineData("\u001bOC", true)]
    [InlineData("\u001b[1;2C", true)]
    [InlineData("\u001b[1;3C", true)]
    [InlineData("\u001b[1;5C", true)]
    [InlineData("\u001bf", true)]
    [InlineData("\u001b[9;15;9;1;0;1_", true)]           // the console's own form: Tab, Right, Alt+F
    [InlineData("\u001b[39;77;0;1;256;1_", true)]
    [InlineData("\u001b[70;33;102;1;2;1_", true)]
    [InlineData("x\u007f\t", true)]                      // shown again once what was typed is gone
    [InlineData("\u001b[D\t", true)]
    [InlineData("\t\u0015", true)]                       // it may take several rows, and Ctrl+U clears one
    [InlineData("\t\u007f", true)]
    [InlineData("\t\u0003", false)]                      // cleared, sent
    [InlineData("\t\r", false)]
    [InlineData("\tx\r", false)]
    [InlineData("\u001b[F", false)]                      // End, Ctrl+E, Ctrl+F, Left, Shift+Tab, Backspace, Esc
    [InlineData("\u0005", false)]
    [InlineData("\u0006", false)]
    [InlineData("\u001b[D", false)]
    [InlineData("\u001b[Z", false)]
    [InlineData("\u001b[9;15;9;1;16;1_", false)]
    [InlineData("\u007f", false)]
    [InlineData("\u001b", false)]
    public void A_key_that_may_have_taken_the_suggested_prompt_leaves_it_unsent(string keys, bool unsent)
    {
        InputGuard.NoteUser("s1", keys);
        Assert.Equal(unsent, InputGuard.HasUnsent("s1"));
        InputGuard.Forget("s1");
        // A client without suggestions (agy, whose prompt cannot be read off its screen).
        InputGuard.NoteUser("s1", keys, suggests: false);
        Assert.False(InputGuard.HasUnsent("s1"));
        InputGuard.Forget("s1");
        InputGuard.ForgetSent("s1");
    }

    [Fact]
    public async Task Tab_without_a_suggestion_holds_a_message_only_until_the_screen_is_seen_empty()
    {
        const string id = "s2";
        try
        {
            InputGuard.NoteUser(id, "\t");
            var next = InputGuard.TakeAsync(id);
            Assert.True(InputGuard.Queued(id));
            // It was taken: text on the screen.
            Assert.False(await InputGuard.FreeIfEmptyAsync(id, _ => Task.FromResult(false), TimeSpan.Zero));
            Assert.False(next.IsCompleted);
            // Another key while the screen was read: it may show in the prompt.
            Assert.False(await InputGuard.FreeIfEmptyAsync(id, _ =>
            {
                InputGuard.NoteUser(id, "\t", DateTimeOffset.Now.AddSeconds(1));
                return Task.FromResult(true);
            }, TimeSpan.Zero));
            Assert.False(next.IsCompleted);
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, _ => Task.FromResult(true), TimeSpan.Zero));
            (await next.WaitAsync(TimeSpan.FromSeconds(10))).Dispose();
            Assert.False(InputGuard.Queued(id));
            // Nothing in it: its screen is not read.
            Assert.False(await InputGuard.FreeIfEmptyAsync(id, _ => throw new InvalidOperationException(), TimeSpan.Zero));
        }
        finally
        {
            InputGuard.Forget(id);
        }
    }

    /// <summary>Left, Delete: the backslash is at the end again, so Enter adds a line to the client's prompt.</summary>
    const string Uncertain = "one\\x\u001b[D\u001b[3~\r";

    [Fact]
    public async Task An_uncertain_Enter_leaves_the_prompt_the_users_until_it_is_seen_empty_for_that_key()
    {
        const string id = "o1";
        try
        {
            var at = DateTimeOffset.Now;
            InputGuard.NoteUser(id, Uncertain, at);
            // Its thread goes from idle to busy by a job of its own or by Reframe's message: nothing here says that the prompt was sent.
            using (InputGuard.Hold(id)) Assert.Contains(id, InputGuard.Unsent());
            Assert.True(InputGuard.UserOwns(id, at + TimeSpan.FromHours(1)));
            Assert.Null(InputGuard.TakeNow(id, out var why));
            Assert.Equal(InputGuard.Blocked.Unsent, why);
            Assert.DoesNotContain(id, InputGuard.Awaited());
            var next = InputGuard.TakeAsync(id);
            Assert.False(next.IsCompleted);
            Assert.Contains(id, InputGuard.Awaited());
            // Seen empty before a newer key: not this prompt.
            InputGuard.NoteUser(id, "\u001b[C", at.AddSeconds(1));
            Assert.False(InputGuard.ReleaseDraft(id, at));
            Assert.False(next.IsCompleted);
            Assert.True(InputGuard.ReleaseDraft(id, InputGuard.LastUserKey(id)));
            using (await next.WaitAsync(TimeSpan.FromSeconds(10))) Assert.DoesNotContain(id, InputGuard.Awaited());
        }
        finally
        {
            InputGuard.Forget(id);
            InputGuard.ForgetSent(id);
        }
    }

    [Fact]
    public async Task The_session_is_held_until_the_keys_that_waited_are_written()
    {
        const string id = "o2";
        try
        {
            var at = DateTimeOffset.Now.AddMinutes(-1);
            var written = new TaskCompletionSource();
            var sent = new List<string>();
            Func<Task> Send(string s) => () => { lock (sent) sent.Add(s); return Task.CompletedTask; };
            using (InputGuard.TakeNow(id, out _))
            {
                InputGuard.NoteUser(id, Uncertain, at);
                Assert.True(InputGuard.Defer(id, () => written.Task));
                // Empty on screen: Reframe's message was sent, and the user's keys are not in yet.
                Assert.False(InputGuard.ReleaseDraft(id, at));
            }
            // Being written: no look at the screen counts, nobody gets the prompt, and what is typed now goes behind it.
            var during = InputGuard.LastUserKey(id);
            Assert.False(InputGuard.ReleaseDraft(id, during));
            Assert.True(InputGuard.Held(id));
            Assert.False(InputGuard.Free(id));
            Assert.Null(InputGuard.TakeNow(id, out var why));
            Assert.Equal(InputGuard.Blocked.Unsent, why);
            Assert.True(InputGuard.Defer(id, Send("a")));
            Assert.True(InputGuard.Defer(id, Send("b")));
            var next = InputGuard.TakeAsync(id);
            await Task.Delay(100);
            Assert.Empty(sent);
            written.SetResult();
            await InputGuard.WrittenAsync(TimeSpan.FromSeconds(10));
            Assert.Equal(["a", "b"], sent);
            Assert.False(InputGuard.Held(id));
            // A look begun before the end does not count, one from now on does.
            Assert.False(InputGuard.ReleaseDraft(id, during));
            Assert.Null(InputGuard.TakeNow(id, out why));
            Assert.Equal(InputGuard.Blocked.Unsent, why);
            Assert.False(next.IsCompleted);
            Assert.True(InputGuard.ReleaseDraft(id, InputGuard.LastUserKey(id)));
            (await next.WaitAsync(TimeSpan.FromSeconds(10))).Dispose();
        }
        finally
        {
            InputGuard.Forget(id);
            InputGuard.ForgetSent(id);
        }
    }

    [Fact]
    public async Task The_next_message_waits_for_the_writes_also_when_the_prompt_is_free()
    {
        const string id = "o3";
        var written = new TaskCompletionSource();
        using (InputGuard.TakeNow(id, out _)) InputGuard.Defer(id, () => written.Task);
        var next = InputGuard.TakeAsync(id);
        Assert.Null(InputGuard.TakeNow(id, out var why));
        Assert.Equal(InputGuard.Blocked.Busy, why);
        await Task.Delay(100);
        Assert.False(next.IsCompleted);
        written.SetResult();
        (await next.WaitAsync(TimeSpan.FromSeconds(10))).Dispose();
        Assert.True(InputGuard.Free(id));
    }

    [Fact]
    public async Task A_write_that_fails_or_never_ends_does_not_hold_the_session()
    {
        const string id = "o4";
        var sent = 0;
        Func<Task>[] bad = [() => throw new InvalidOperationException(), () => Task.FromException(new InvalidOperationException()), () => new TaskCompletionSource().Task];
        using (InputGuard.TakeNow(id, out _))
            foreach (var send in bad)
            {
                InputGuard.Defer(id, send);
                InputGuard.Defer(id, () => { Interlocked.Increment(ref sent); return Task.CompletedTask; });
            }
        await InputGuard.WrittenAsync(TimeSpan.FromSeconds(30));
        Assert.Equal(3, sent);
        Assert.False(InputGuard.Held(id));
    }

    [Fact]
    public async Task A_prompt_seen_empty_is_looked_at_again()
    {
        const string id = "o5";
        var settled = TimeSpan.FromMilliseconds(300);
        async Task<(bool Freed, int Looks)> Look(DateTimeOffset key, Func<int, bool> empty)
        {
            InputGuard.Forget(id);
            InputGuard.NoteUser(id, "\u001b[A", key);
            var looks = 0;
            var freed = await InputGuard.FreeIfEmptyAsync(id, _ => Task.FromResult(empty(++looks)), settled, TimeSpan.Zero);
            Assert.Equal(!freed, InputGuard.Unsent().Contains(id));
            return (freed, looks);
        }
        try
        {
            Assert.Equal((true, 2), await Look(DateTimeOffset.Now.AddMinutes(-1), _ => true));
            // The host took the key together with the first look: the client draws it after that.
            Assert.Equal((false, 2), await Look(DateTimeOffset.Now.AddMinutes(-1), look => look == 1));
            Assert.Equal((false, 1), await Look(DateTimeOffset.Now.AddMinutes(-1), _ => false));
            Assert.Equal((true, 2), await Look(DateTimeOffset.Now, _ => true));
            // The key was drawn meanwhile; text seen at once is told at once.
            Assert.Equal((false, 2), await Look(DateTimeOffset.Now, look => look == 1));
            Assert.Equal((false, 1), await Look(DateTimeOffset.Now, _ => false));
            // Another key while it waits.
            Assert.Equal((false, 1), await Look(DateTimeOffset.Now, _ =>
            {
                InputGuard.NoteUser(id, "\u001b[B", DateTimeOffset.Now.AddSeconds(1));
                return true;
            }));
        }
        finally
        {
            InputGuard.Forget(id);
        }
    }

    [Fact]
    public async Task The_second_look_comes_two_seconds_after_the_first_ones_answer()
    {
        const string id = "o6";
        try
        {
            InputGuard.NoteUser(id, "\u001b[A", DateTimeOffset.Now.AddMinutes(-1));
            var clock = System.Diagnostics.Stopwatch.StartNew();
            var looks = 0;
            TimeSpan answered = default, second = default;
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, async _ =>
            {
                if (++looks == 2)
                {
                    second = clock.Elapsed;
                    Assert.Contains(id, InputGuard.Unsent());
                    return true;
                }
                // The answer takes a moment: the time counts from it, not from the question.
                await Task.Delay(300);
                answered = clock.Elapsed;
                return true;
            }, TimeSpan.Zero));
            Assert.Equal(2, looks);
            // A timer may fire a tick early.
            Assert.True(second - answered > InputGuard.LookAgain - TimeSpan.FromMilliseconds(50), $"{second - answered}");
        }
        finally
        {
            InputGuard.Forget(id);
        }
    }

    [Theory]
    [InlineData("a key")]
    [InlineData("a key not written yet")]
    [InlineData("the process ended")]
    public async Task Nothing_is_let_go_when_something_happens_between_the_looks(string what)
    {
        const string id = "o7";
        try
        {
            InputGuard.NoteUser(id, "\u001b[A", DateTimeOffset.Now.AddMinutes(-1));
            var looks = 0;
            var first = new TaskCompletionSource<bool>();
            var freeing = InputGuard.FreeIfEmptyAsync(id, _ => ++looks == 1 ? first.Task : Task.FromResult(true), TimeSpan.Zero, TimeSpan.FromMilliseconds(300));
            first.SetResult(true);
            if (what == "the process ended") InputGuard.Forget(id);
            else
            {
                var keys = InputGuard.NoteUser(id, "\u001b[B");
                if (what == "a key not written yet") InputGuard.Write(id, () => new TaskCompletionSource().Task, keys);
            }
            Assert.False(await freeing);
            Assert.Equal(1, looks);
            Assert.Equal(what != "the process ended", InputGuard.Unsent().Contains(id));
        }
        finally
        {
            InputGuard.Forget(id);
        }
    }

    [Fact]
    public void A_character_in_the_consoles_own_form_is_text_in_the_prompt()
    {
        const string a = "\u001b[65;30;97;1;0;1_\u001b[65;30;97;0;0;1_", at = "\u001b[81;16;64;1;9;1_";
        var sent = 0;
        void Sent(string id) { if (id == "c1") sent++; }
        InputGuard.Sent += Sent;
        try
        {
            // The letter down and up; a character with AltGr.
            foreach (var text in new[] { a, at })
            {
                InputGuard.NoteUser("c1", text);
                Assert.Contains("c1", InputGuard.Unsent());
                Assert.Null(InputGuard.TakeNow("c1", out var why));
                Assert.Equal(InputGuard.Blocked.Unsent, why);
                InputGuard.Forget("c1");
            }
            // Shift alone, a key coming up, an arrow, Alt with a letter.
            foreach (var none in new[] { "\u001b[16;42;0;1;16;1_", "\u001b[65;30;97;0;0;1_", "\u001b[37;75;0;1;256;1_", "\u001b[66;48;98;1;2;1_" })
            {
                InputGuard.NoteUser("c1", none);
                Assert.DoesNotContain("c1", InputGuard.Unsent());
                Assert.False(InputGuard.UserWrote("c1"));
                InputGuard.Forget("c1");
            }
            // Deleted, and sent.
            InputGuard.NoteUser("c1", "\u001b[16;42;0;1;16;1_" + a + "\u001b[8;14;8;1;0;1_\u001b[8;14;8;0;0;1_");
            Assert.DoesNotContain("c1", InputGuard.Unsent());
            InputGuard.Forget("c1");
            InputGuard.NoteUser("c1", a + "\u001b[13;28;13;1;0;1_\u001b[13;28;13;0;0;1_");
            Assert.DoesNotContain("c1", InputGuard.Unsent());
            Assert.Equal(1, sent);
        }
        finally
        {
            InputGuard.Sent -= Sent;
            InputGuard.Forget("c1");
            InputGuard.ForgetSent("c1");
        }
    }

    [Fact]
    public void The_users_first_text_is_told_once_and_not_their_navigation_or_a_restored_prompt()
    {
        var wrote = 0;
        void Wrote(string id) { if (id == "t1") wrote++; }
        InputGuard.Wrote += Wrote;
        try
        {
            foreach (var none in new[] { "\u001b[?0u", "\u001b[I", "\u001b[A", "\t", "\r", "\u0003" }) InputGuard.NoteUser("t1", none);
            Assert.Equal(0, wrote);
            InputGuard.NoteUser("t1", "x");
            Assert.Equal(1, wrote);
            InputGuard.NoteUser("t1", "y\u0003z");
            Assert.Equal(1, wrote);
            InputGuard.Restore("t1");
            InputGuard.NoteUser("t1", "\u001b[C");
            Assert.Equal(1, wrote);
            InputGuard.NoteUser("t1", "\u001b[200~pasted\u001b[201~");
            Assert.Equal(2, wrote);
        }
        finally
        {
            InputGuard.Wrote -= Wrote;
            InputGuard.Forget("t1");
            InputGuard.ForgetSent("t1");
        }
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
