namespace Reframe.Shell.Core;

/// <summary>
/// Keeps the user's typing and Reframe's own messages to a thread (a wake, a task, a monitor's note, a report) apart.
/// <list type="bullet">
/// <item>The user owns a thread's prompt while they write in it: from their first key until they send it (Enter), clear
/// it (Ctrl+C, Ctrl+U, or deleting what they wrote), and for a moment after any key. Reframe's messages to that thread
/// wait in its queue meanwhile (<see cref="TakeAsync"/>), one after another, instead of being typed into the half-written
/// prompt and sent with it.</item>
/// <item>While a message is going in, the keys the user types into that thread wait (<see cref="Defer"/>), and follow
/// it in order afterwards, so the two never mix.</item>
/// </list>
/// What the user writes is followed from the keys only (the prompt is not read): a key whose effect is not known (the
/// history's up and down arrows, Ctrl+W) keeps the prompt owned until it is sent or cleared.
/// </summary>
public static class InputGuard
{
    /// <summary>How long after the user's last key the prompt stays theirs, even when what they wrote was deleted.</summary>
    public static readonly TimeSpan Quiet = TimeSpan.FromSeconds(3);

    static readonly object Gate = new();
    static readonly Dictionary<string, (int Holds, List<Func<Task>> Waiting)> Sessions = new();
    static readonly Dictionary<string, Draft> Drafts = new();

    /// <summary>When the user last sent something, or may have, in each session, until <see cref="SentSince"/> forgets it.</summary>
    static readonly Dictionary<string, DateTimeOffset> SentAt = new();
    static readonly Dictionary<string, SemaphoreSlim> Turns = new();

    sealed class Draft
    {
        /// <summary>About how many characters the user's prompt holds; Unknown when a key's effect is not known.</summary>
        public int Chars;
        public bool Unknown;
        /// <summary>A key other than text since the last Enter (an arrow, a deletion, Ctrl or Alt with a key): what Enter
        /// then sends, if anything, is not known from the keys.</summary>
        public bool Edited;
        /// <summary>The prompt's text may take more than one row, the cursor may not be at its end, and the last character
        /// is a backslash: what Ctrl+U or Enter leaves is then not known. Void once the prompt is empty.</summary>
        public bool Several, Moved, Backslash;
        /// <summary>The user typed or pasted text or sent something since the process started, also when it was deleted
        /// again (<see cref="UserWrote"/>).</summary>
        public bool Wrote;
        /// <summary>An escape sequence the last input ended in: a report that comes in two parts is read as one.</summary>
        public string Split = "";
        public DateTimeOffset LastKey;
        /// <summary>The user let Reframe's messages in (<see cref="ReleaseDraft"/>): free without the quiet time, until
        /// their next key.</summary>
        public bool Released;
        /// <summary>Completed (and replaced) when the prompt may have become free.</summary>
        public TaskCompletionSource Changed = new(TaskCreationOptions.RunContinuationsAsynchronously);
    }

    /// <summary>The user's input to a session, as their terminal sends it: what it does to their prompt is noted.
    /// <paramref name="columns"/>: how wide the session's terminal is; 0 when that is not known.</summary>
    public static void NoteUser(string sessionId, string data, int columns = 80) => NoteUser(sessionId, data, DateTimeOffset.Now, columns);

    /// <summary>The columns of a row the prompt's text does not get: its mark, the cursor and a margin.</summary>
    const int PromptMargin = 8;

    /// <summary>The user sent a prompt in a session (typed or pasted, then Enter): raised on the thread that noted it, after
    /// the note. Enter on an empty prompt sends nothing.</summary>
    public static event Action<string>? Sent;

    /// <summary>Enter after other keys (the history, a deletion, the cursor): it may have sent a prompt or nothing, which
    /// only the thread's next turn tells. Raised as <see cref="Sent"/> is.</summary>
    public static event Action<string>? MaybeSent;

    public static void NoteUser(string sessionId, string data, DateTimeOffset now, int columns = 80)
    {
        TaskCompletionSource? changed = null;
        bool sent = false, maybe = false;
        lock (Gate)
        {
            if (!Drafts.TryGetValue(sessionId, out var draft)) Drafts[sessionId] = draft = new Draft();
            var keyed = false;
            // A lone ESC (or Alt+[) is a key of its own unless a report's rest follows: keys come one character at a time.
            var joined = draft.Split.Length > 2 || draft.Split.Length > 0 && data.Length > 1 && (draft.Split.Length == 2 || data[0] is '[' or ']' or 'P' or '_' or '^');
            if (joined) data = draft.Split + data;
            draft.Split = "";
            for (var i = 0; i < data.Length; i++)
            {
                var c = data[i];
                if (draft.Chars == 0 && !draft.Unknown) draft.Several = draft.Moved = draft.Backslash = false;
                if (c == '\u001b' && i + 1 < data.Length)
                {
                    var next = data[i + 1];
                    if (next == '[')
                    {
                        // CSI: parameters, then a final byte. A paste's text counts as written.
                        var end = i + 2;
                        while (end < data.Length && data[end] is < '@' or > '~') end++;
                        var sequence = data[(i + 2)..Math.Min(end + 1, data.Length)];
                        if (sequence == "200~")
                        {
                            var close = data.IndexOf("\u001b[201~", end + 1, StringComparison.Ordinal);
                            var text = close < 0 ? data[(end + 1)..] : data[(end + 1)..close];
                            draft.Chars += text.Length;
                            draft.Wrote |= text.Length > 0;
                            draft.Several |= text.Any(t => t is '\r' or '\n' or >= Wide);
                            draft.Backslash = text.EndsWith('\\');
                            keyed = true;
                            i = close < 0 ? data.Length : close + 5;
                            continue;
                        }
                        if (end >= data.Length && !joined)
                        {
                            draft.Split = data[i..];
                            if (sequence.Length > 0) break;
                        }
                        // Mouse and focus reports are not the user writing, nor the terminal's answers to the program's
                        // queries: device attributes and modes (?…c, >…c, ?…$y, ?…u), the cursor's position (…;…R),
                        // status (…n), window reports (…t), attributes, modes and parameters without a mark (…c, …$y, …x).
                        if (sequence.StartsWith('<') || sequence.StartsWith('M') || sequence is "I" or "O"
                            || sequence.Length > 0 && sequence[0] is '?' or '>' or '='
                            || sequence.EndsWith('R') && sequence.Contains(';') || sequence.EndsWith('n') || sequence.EndsWith('t')
                            || sequence.EndsWith('c') || sequence.EndsWith('y') || sequence.EndsWith('x'))
                        {
                            i = end;
                            continue;
                        }
                        if (PlainKey(sequence) is { } plain)
                        {
                            data = data[..i] + plain + data[(end + 1)..];
                            i--;
                            continue;
                        }
                        keyed = true;
                        draft.Edited = true;
                        draft.Wrote |= KeyEventWrites(sequence);
                        // Delete, Shift+Tab (the client's mode) and Esc leave the cursor where it is.
                        draft.Moved |= sequence is not ("3~" or "Z" or "9;2u" or "27u");
                        if (sequence is "A" or "B") draft.Unknown = true;       // the history: an old prompt in it
                        else if (sequence == "3~" && draft.Moved) Deleted(draft);     // at the end of the text it removes nothing
                        i = end;
                        continue;
                    }
                    // An OSC, DCS, APC or PM string up to its BEL or ST: the terminal's answer to a query (agy asks for
                    // the background colour as it starts), not the user writing. Without its end it is Alt+key.
                    if (next is ']' or 'P' or '_' or '^')
                    {
                        var bel = next == ']' ? data.IndexOf('\u0007', i + 2) : -1;
                        var st = data.IndexOf("\u001b\\", i + 2, StringComparison.Ordinal);
                        var stop = bel >= 0 && (st < 0 || bel < st) ? bel : st >= 0 ? st + 1 : -1;
                        if (stop >= 0)
                        {
                            i = stop;
                            continue;
                        }
                        if (!joined)
                        {
                            draft.Split = data[i..];
                            if (draft.Split.Length > 2) break;
                        }
                    }
                    keyed = true;
                    draft.Edited |= next != '\r';
                    draft.Moved |= next != '\r';
                    draft.Backslash = false;
                    if (next == 'O')
                    {
                        if (i + 2 < data.Length && data[i + 2] is 'A' or 'B') draft.Unknown = true;
                        i += 2;
                        continue;
                    }
                    // Alt+key; Alt+Enter is a new line in the prompt.
                    if (next == '\r')
                    {
                        draft.Chars++;
                        draft.Wrote = draft.Several = true;
                    }
                    // Alt+V pastes an image (PasteText.ImagePasteKey): a prompt of its own.
                    else if (next is 'v' or 'V') draft.Unknown = draft.Wrote = true;
                    i++;
                    continue;
                }
                keyed = true;
                if (c == '\u001b') draft.Split = "\u001b";
                draft.Edited |= c < ' ' && c is not ('\r' or '\n') || c == '\u007f';
                draft.Moved |= c < ' ' && c is not ('\r' or '\n' or '\b' or '\u001b' or '\u0015');
                var backslash = draft.Backslash;
                draft.Backslash = c == '\\';
                switch (c)
                {
                    case '\r':
                        // Sent: the prompt is empty again.
                        var unsure = draft.Edited || draft.Unknown;
                        if (unsure || draft.Chars > 0) SentAt[sessionId] = now;
                        sent |= !unsure && draft.Chars > 0;
                        maybe |= unsure;
                        // After a backslash Claude Code adds a line instead: nothing is sent, and the prompt stays.
                        if (backslash)
                        {
                            sent = false;
                            maybe = draft.Unknown = draft.Several = true;
                            break;
                        }
                        draft.Chars = 0;
                        draft.Unknown = false;
                        draft.Edited = false;
                        break;
                    case '\u0015' when draft.Unknown || draft.Several || draft.Moved || draft.Chars > columns - PromptMargin:
                        // Ctrl+U clears the cursor's row up to the cursor, also of one long line that wraps: the other rows
                        // and what is after the cursor stay.
                        draft.Unknown |= draft.Chars > 0;
                        break;
                    case '\u0003' or '\u0015':
                        // Ctrl+C clears Claude Code's whole prompt, Ctrl+U its only row.
                        draft.Chars = 0;
                        draft.Unknown = false;
                        break;
                    case '\u007f' or '\b':
                        Deleted(draft);
                        break;
                    case '\u0017' or '\u0016' or '\u0019' or '\u001f' or '\u0010' or '\u000e' or '\u0012' or '\u0013' or '\u0007':
                        draft.Unknown = true;
                        // Ctrl+V pastes an image; Ctrl+W deletes a word; Ctrl+Y and Ctrl+_ bring back what was cleared, Ctrl+P
                        // and Ctrl+N an old prompt, Ctrl+R a found one, Ctrl+S a stashed one, Ctrl+G the editor's text.
                        draft.Wrote |= c == '\u0016';
                        break;
                    case '\n':
                        draft.Chars++;
                        draft.Wrote = draft.Several = true;
                        break;
                    default:
                        if (c < ' ') break;
                        draft.Chars++;
                        draft.Wrote = true;
                        draft.Several |= c >= Wide;
                        break;
                }
            }
            if (!keyed) return;
            draft.LastKey = now;
            draft.Released = false;
            changed = draft.Changed;
            draft.Changed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        }
        changed.TrySetResult();
        if (sent) Sent?.Invoke(sessionId);
        else if (maybe) MaybeSent?.Invoke(sessionId);
    }

    /// <summary>A character deleted. The last one leaves the prompt empty only when the cursor stayed at the end of the text:
    /// moved, a deletion may have found nothing on its side while text is left on the other.</summary>
    static void Deleted(Draft draft)
    {
        if (draft.Chars == 0) return;
        draft.Chars--;
        draft.Unknown |= draft.Chars == 0 && draft.Moved;
    }

    /// <summary>From here on a character can take two columns: how many rows the prompt takes is not known from its count.</summary>
    const char Wide = '\u1100';

    /// <summary>What a key of the client's keyboard mode (ESC[>5u: code:shifted:base;modifiers u) sends without that mode, so
    /// that it means the same here; null for one that only moves or edits (Esc, Tab, Alt with a letter). Letters, Enter,
    /// Backspace, Delete and the arrows come plain in both; the numpad's do not. Shift+Enter is the new line it makes.</summary>
    static string? PlainKey(string sequence)
    {
        if (!sequence.EndsWith('u')) return null;
        var fields = sequence[..^1].Split(';');
        if (!int.TryParse(fields[0].Split(':')[0], out var code)) return null;
        var modifiers = fields.Length > 1 && int.TryParse(fields[1].Split(':')[0], out var sum) ? sum - 1 & 7 : 0;
        bool shift = (modifiers & 1) != 0, alt = (modifiers & 2) != 0, ctrl = (modifiers & 4) != 0;
        return code switch
        {
            13 or 57414 => alt ? TerminalKeys.Newline : ctrl ? "\n" : shift ? TerminalKeys.Newline : "\r",
            127 when !alt => ctrl ? "\b" : "\u007f",
            'v' when alt && !ctrl => "\u001bv",
            >= 'a' and <= 'z' when ctrl && !alt => ((char)(code & 0x1f)).ToString(),
            // Ctrl with a sign may be the client's undo (Ctrl+_), whichever key the layout has it on.
            > ' ' and < 127 when ctrl && !alt => "\u001f",
            >= 57399 and <= 57413 when !alt && !ctrl => "0123456789./*-+"[code - 57399].ToString(),
            57419 when modifiers == 0 => "\u001b[A",
            57420 when modifiers == 0 => "\u001b[B",
            57426 when modifiers == 0 => "\u001b[3~",
            _ => null,
        };
    }

    /// <summary>Whether a key event of the Windows console's own form (Vk;Sc;Uc;Kd;Cs;Rc_, which the ConPTY asks for until the
    /// client sets its own keyboard mode) is a character going down: Shift alone and a key coming up write nothing.</summary>
    static bool KeyEventWrites(string sequence) =>
        sequence.EndsWith('_') && sequence[..^1].Split(';') is [_, _, var unicode, "1", ..] && int.TryParse(unicode, out var code) && code >= ' ' && code != 0x7f;

    /// <summary>The sessions the user sent something in since <paramref name="since"/> (e.g. a /rename typed in the CLI);
    /// older ones are forgotten. An Enter typed while Reframe holds the input, or a transcript written late, is still
    /// seen at a later call within that time.</summary>
    public static List<string> SentSince(DateTimeOffset since)
    {
        lock (Gate)
        {
            foreach (var old in SentAt.Where(e => e.Value < since).Select(e => e.Key).ToList()) SentAt.Remove(old);
            return SentAt.Keys.ToList();
        }
    }

    /// <summary>A rename made in Reframe supersedes what the user sent before it: those Enters are no longer checked.</summary>
    public static void ForgetSent(string sessionId)
    {
        lock (Gate) SentAt.Remove(sessionId);
    }

    /// <summary>The session started again (a new process): its prompt is empty.</summary>
    public static void Forget(string sessionId)
    {
        TaskCompletionSource? changed = null;
        lock (Gate)
        {
            if (Drafts.Remove(sessionId, out var draft)) changed = draft.Changed;
        }
        changed?.TrySetResult();
    }

    /// <summary>The user says the prompt holds nothing of theirs (the key count can be wrong): it is free once the quiet
    /// time after their last key (until they type again). When they last typed is kept (other checks read it).</summary>
    public static void ReleaseDraft(string sessionId) => ReleaseDraft(sessionId, null);

    /// <summary><see cref="ReleaseDraft(string)"/>, only while <paramref name="lastKey"/> still is the user's last key (null:
    /// whatever it is): a prompt seen empty before a newer key may not be. True when it was let go.</summary>
    public static bool ReleaseDraft(string sessionId, DateTimeOffset? lastKey)
    {
        TaskCompletionSource? changed = null;
        lock (Gate)
        {
            if (Drafts.TryGetValue(sessionId, out var draft) && (lastKey is null || draft.LastKey == lastKey))
            {
                draft.Chars = 0;
                draft.Unknown = false;
                draft.Released = true;
                changed = draft.Changed;
                draft.Changed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            }
        }
        changed?.TrySetResult();
        return changed is not null;
    }

    /// <summary>The sessions whose prompt holds what the user wrote and did not send (or a key whose effect is not known).</summary>
    public static List<string> Unsent()
    {
        lock (Gate) return Drafts.Where(d => d.Value.Chars > 0 || d.Value.Unknown).Select(d => d.Key).ToList();
    }

    /// <summary>A restarted shell: the session (the same process) still holds the user's unsent prompt, so it is theirs
    /// until they send or clear it. <paramref name="wrote"/>: whether they wrote in it (<see cref="UserWrote"/>), and did
    /// not only press a key whose effect is not known.</summary>
    public static void Restore(string sessionId, bool wrote = true)
    {
        lock (Gate) Drafts[sessionId] = new Draft { Unknown = true, Wrote = wrote, LastKey = DateTimeOffset.Now };
    }

    /// <summary>Whether the user typed or pasted text in the session's terminal since its process started. Never through
    /// what the terminal sends by itself, nor a key that writes nothing (<see cref="LastUserKey"/> tells those).</summary>
    public static bool UserWrote(string sessionId)
    {
        lock (Gate) return Drafts.TryGetValue(sessionId, out var draft) && draft.Wrote;
    }

    /// <summary>When the user last pressed a key in the session's terminal (since its process started), or null. The
    /// terminal's reports leave none, though they are followed here too.</summary>
    public static DateTimeOffset? LastUserKey(string sessionId)
    {
        lock (Gate) return Drafts.TryGetValue(sessionId, out var draft) && draft.LastKey != default ? draft.LastKey : null;
    }

    /// <summary>Whether the user owns the session's prompt (writing in it, or what they wrote is not sent).</summary>
    public static bool UserOwns(string sessionId) => UserOwns(sessionId, DateTimeOffset.Now);

    public static bool UserOwns(string sessionId, DateTimeOffset now)
    {
        lock (Gate) return Wait(sessionId, now) is not null;
    }

    /// <summary>Null when the prompt is free; else how long until it may be (infinite until the user sends or clears it).</summary>
    static TimeSpan? Wait(string sessionId, DateTimeOffset now)
    {
        if (!Drafts.TryGetValue(sessionId, out var draft)) return null;
        if (draft.Chars > 0 || draft.Unknown) return Timeout.InfiniteTimeSpan;
        if (draft.Released) return null;
        var left = draft.LastKey + Quiet - now;
        return left > TimeSpan.Zero ? left : null;
    }

    /// <summary>Whether Reframe is typing into the session now (the user's input waits for it, <see cref="Defer"/>).</summary>
    public static bool Held(string sessionId)
    {
        lock (Gate) return Sessions.ContainsKey(sessionId);
    }

    /// <summary>Whether <see cref="TakeAsync"/> would take the session's prompt at once: no other writer has it and the
    /// user does not own it.</summary>
    public static bool Free(string sessionId)
    {
        lock (Gate)
            return (!Turns.TryGetValue(sessionId, out var turn) || turn.CurrentCount > 0) && Wait(sessionId, DateTimeOffset.Now) is null;
    }

    /// <summary>The session's queue: waits for the messages before this one, then until the user does not own the
    /// prompt, and holds the user's input while the caller types. Dispose when the message is in.</summary>
    public static async Task<IDisposable> TakeAsync(string sessionId, CancellationToken cancel = default)
    {
        SemaphoreSlim turn;
        lock (Gate)
        {
            if (Turns.TryGetValue(sessionId, out var queue)) turn = queue;
            else Turns[sessionId] = turn = new SemaphoreSlim(1, 1);
        }
        await turn.WaitAsync(cancel);
        try
        {
            while (true)
            {
                Task changed;
                TimeSpan wait;
                lock (Gate)
                {
                    if (Wait(sessionId, DateTimeOffset.Now) is not { } left)
                    {
                        var hold = HoldLocked(sessionId);
                        return new Taken(hold, turn);
                    }
                    wait = left;
                    changed = Drafts[sessionId].Changed.Task;
                }
                await Task.WhenAny(changed, Task.Delay(wait, cancel));
                cancel.ThrowIfCancellationRequested();
            }
        }
        catch
        {
            turn.Release();
            throw;
        }
    }

    sealed class Taken(IDisposable hold, SemaphoreSlim turn) : IDisposable
    {
        int done;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref done, 1) == 1) return;
            hold.Dispose();
            turn.Release();
        }
    }

    /// <summary>What keeps a message of the user's own (the chat view's) from being typed into a session now.</summary>
    public enum Blocked { No, Unsent, Busy }

    /// <summary>Takes the session's prompt at once for one message of the user's, without the quiet time after their last key.
    /// Null, and why, when the prompt holds something not sent or another message is being typed.</summary>
    public static IDisposable? TakeNow(string sessionId, out Blocked why)
    {
        lock (Gate)
        {
            if (!Turns.TryGetValue(sessionId, out var turn)) Turns[sessionId] = turn = new SemaphoreSlim(1, 1);
            why = Drafts.TryGetValue(sessionId, out var draft) && (draft.Chars > 0 || draft.Unknown) ? Blocked.Unsent
                : Sessions.ContainsKey(sessionId) || !turn.Wait(0) ? Blocked.Busy : Blocked.No;
            return why == Blocked.No ? new Taken(HoldLocked(sessionId), turn) : null;
        }
    }

    /// <summary>The user sent something in the session without its terminal (the chat view): <see cref="SentSince"/> tells it.</summary>
    public static void NoteSent(string sessionId)
    {
        lock (Gate) SentAt[sessionId] = DateTimeOffset.Now;
    }

    /// <summary>Starts holding the user's input to the session; dispose to let what waited go through.</summary>
    public static IDisposable Hold(string sessionId)
    {
        lock (Gate) return HoldLocked(sessionId);
    }

    static IDisposable HoldLocked(string sessionId)
    {
        Sessions[sessionId] = Sessions.TryGetValue(sessionId, out var held) ? (held.Holds + 1, held.Waiting) : (1, []);
        return new Release(sessionId);
    }

    /// <summary>True when the input was kept back (it is sent once the hold ends); false when the caller sends it now.</summary>
    public static bool Defer(string sessionId, Func<Task> send)
    {
        lock (Gate)
        {
            if (!Sessions.TryGetValue(sessionId, out var held)) return false;
            held.Waiting.Add(send);
            return true;
        }
    }

    sealed class Release(string sessionId) : IDisposable
    {
        int done;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref done, 1) == 1) return;
            List<Func<Task>>? flush = null;
            lock (Gate)
            {
                var (holds, waiting) = Sessions[sessionId];
                if (holds > 1) Sessions[sessionId] = (holds - 1, waiting);
                else
                {
                    Sessions.Remove(sessionId);
                    flush = waiting;
                }
            }
            if (flush is { Count: > 0 }) _ = Task.Run(async () => { foreach (var send in flush) await send(); });
        }
    }
}
