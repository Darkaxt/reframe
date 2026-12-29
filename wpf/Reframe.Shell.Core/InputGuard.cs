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
public static partial class InputGuard
{
    /// <summary>How long after the user's last key the prompt stays theirs, even when what they wrote was deleted.</summary>
    public static readonly TimeSpan Quiet = TimeSpan.FromSeconds(3);

    static readonly object Gate = new();
    static readonly Dictionary<string, HeldInput> Sessions = new();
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
        /// <summary>The prompt's text may take more than one row, and the cursor may not be at its end: what Ctrl+U leaves is
        /// then not known. Void once the prompt is empty.</summary>
        public bool Several, Moved;
        /// <summary>The last characters before the cursor: after a backslash, also one that a deletion brought there, Enter adds a
        /// line and sends nothing. Known only until the cursor moves (<see cref="Moved"/>) or a key does what the count of
        /// characters does not tell (TailLost). Cut: text before them was not kept; Pasted: some of the text was pasted, and the
        /// client may delete that whole. Backslash: there was one anywhere in what was typed or pasted. All void once the
        /// prompt is empty.</summary>
        public string Tail = "";
        public bool TailLost, Cut, Pasted, Backslash;
        /// <summary>The user typed or pasted text or sent something since the process started, also when it was deleted
        /// again (<see cref="UserWrote"/>).</summary>
        public bool Wrote;
        /// <summary>The user wrote here since this shell follows the session (a restored prompt is not that), and that was told
        /// (<see cref="InputGuard.Wrote"/>).</summary>
        public bool Typed, Told;
        /// <summary>An escape sequence the last input ended in: a report that comes in two parts is read as one.</summary>
        public string Split = "";
        /// <summary>When the user's last key was pressed, or the last write of one ended: a look at the screen begun before does
        /// not show it.</summary>
        public DateTimeOffset LastKey;
        public Unfinished Writes = new();
        /// <summary>The user let Reframe's messages in (<see cref="ReleaseDraft"/>): free without the quiet time, until
        /// their next key.</summary>
        public bool Released;
        /// <summary>Completed (and replaced) when the prompt may have become free.</summary>
        public TaskCompletionSource Changed = new(TaskCreationOptions.RunContinuationsAsynchronously);
    }

    /// <summary>The writes of the user's keys to one process that started and have not ended (<see cref="StartWrite"/>).</summary>
    sealed class Unfinished
    {
        public int Count;
    }

    /// <summary>The user's input to a session, as their terminal sends it: what it does to their prompt is noted.
    /// <paramref name="columns"/>: how wide the session's terminal is; 0 when that is not known. <paramref name="suggests"/>: its client
    /// shows suggested prompts (<see cref="TakesSuggestion"/>).</summary>
    /// <returns>False when it was only what the terminal reports by itself.</returns>
    public static bool NoteUser(string sessionId, string data, int columns = 80, bool suggests = true) => NoteUser(sessionId, data, DateTimeOffset.Now, columns, suggests);

    /// <summary>The columns of a row the prompt's text does not get: its mark, the cursor and a margin.</summary>
    const int PromptMargin = 8;

    /// <summary>The user sent a prompt in a session (typed or pasted, then Enter): raised on the thread that noted it, after
    /// the note. Enter on an empty prompt sends nothing.</summary>
    public static event Action<string>? Sent;

    /// <summary>Enter after other keys (the history, a deletion, the cursor): it may have sent a prompt or nothing, which
    /// only the thread's next turn tells. Raised as <see cref="Sent"/> is.</summary>
    public static event Action<string>? MaybeSent;

    /// <summary>The user typed or pasted text in a session, for the first time since its process or this shell started. Raised
    /// as <see cref="Sent"/> is, before it.</summary>
    public static event Action<string>? Wrote;

    public static bool NoteUser(string sessionId, string data, DateTimeOffset now, int columns = 80, bool suggests = true)
    {
        TaskCompletionSource? changed = null;
        bool wrote = false, sent = false, maybe = false;
        lock (Gate)
        {
            if (!Drafts.TryGetValue(sessionId, out var draft)) Drafts[sessionId] = draft = new Draft();
            var keyed = false;
            // A lone ESC (or Alt+[) is a key of its own unless a report's rest follows: keys come one character at a time.
            var joined = draft.Split.Length > 2 || draft.Split.Length > 0 && data.Length > 1 && (draft.Split.Length == 2 || data[0] is '[' or ']' or 'P' or '_' or '^');
            if (joined) data = draft.Split + data;
            draft.Split = "";
            for (var at = 0; at < data.Length;)
            {
                var piece = Read(data, at, joined);
                at = piece.Next;
                if (piece.Split.Length > 0) draft.Split = piece.Split;
                if (piece.Kind == PieceKind.None) continue;
                keyed = true;
                var empty = draft.Chars == 0 && !draft.Unknown;
                var enter = Apply(draft, piece, columns);
                draft.Unknown |= empty && suggests && TakesSuggestion(piece);
                if (enter == Enter.Nothing) continue;
                SentAt[sessionId] = now;
                sent = enter == Enter.Sent || sent && enter == Enter.Maybe;
                maybe |= enter != Enter.Sent;
            }
            if (!keyed) return false;
            wrote = draft.Typed && !draft.Told;
            draft.Told |= wrote;
            draft.LastKey = now;
            draft.Released = false;
            changed = draft.Changed;
            draft.Changed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        }
        changed.TrySetResult();
        if (wrote) Wrote?.Invoke(sessionId);
        if (sent) Sent?.Invoke(sessionId);
        else if (maybe) MaybeSent?.Invoke(sessionId);
        return true;
    }

    /// <summary>Whether the key, in an empty prompt, takes over the prompt Claude Code suggests there: Tab, Right (also with Shift, Alt or
    /// Ctrl) and Alt+F. Whether one is shown is not known here: without one the prompt stays empty, which its screen tells. Observed
    /// in 2.1.358: End, Ctrl+E, Ctrl+F, Shift+Tab, Enter and the other keys take none, and none is taken once text is typed.</summary>
    static bool TakesSuggestion(Piece piece) => piece.Kind switch
    {
        PieceKind.Character => piece.Text == "\t",
        PieceKind.Alt => piece.Text is "OC" or "f",
        PieceKind.Sequence => piece.Text == "C" || piece.Text.StartsWith("1;") && piece.Text.EndsWith('C'),
        _ => false,
    };

    /// <summary>What an Enter did: sent the prompt, may have (it is empty either way), or added a line to it, for certain or perhaps:
    /// then the prompt is not known until its screen is seen empty. A turn that starts proves nothing: a job of the thread's own, a
    /// wake-up or a message of Reframe's starts one too (#875).</summary>
    enum Enter { Nothing, Sent, Maybe, Line }

    /// <summary>What the piece does to the prompt.</summary>
    static Enter Apply(Draft draft, Piece piece, int columns)
    {
        if (draft.Chars == 0 && !draft.Unknown)
        {
            draft.Several = draft.Moved = draft.TailLost = draft.Cut = draft.Pasted = draft.Backslash = false;
            draft.Tail = "";
        }
        switch (piece.Kind)
        {
            case PieceKind.Paste:
                Write(draft, piece.Text);
                draft.Pasted = true;
                draft.Several |= piece.Text.Any(t => t is '\r' or '\n' or >= Wide);
                break;
            case PieceKind.Sequence:
                draft.Edited = true;
                // Delete, Shift+Tab (the client's mode) and Esc leave the cursor where it is.
                draft.Moved |= piece.Text is not ("3~" or "Z" or "9;2u" or "27u");
                // Esc twice clears the prompt.
                draft.TailLost |= piece.Text == "27u";
                if (piece.Text is "A" or "B") draft.Unknown = true;       // the history: an old prompt in it
                else if (piece.Text == "3~" && draft.Moved) Deleted(draft);     // at the end of the text it removes nothing
                break;
            case PieceKind.Idle:
                break;
            case PieceKind.Alt:
                ApplyAlt(draft, piece.Text);
                break;
            default:
                return ApplyCharacter(draft, piece.Text[0], columns);
        }
        return Enter.Nothing;
    }

    /// <summary>Alt with a key; Alt+Enter is a new line in the prompt.</summary>
    static void ApplyAlt(Draft draft, string key)
    {
        if (key == "\r")
        {
            Write(draft, "\n");
            draft.Several = true;
            return;
        }
        draft.Edited = draft.Moved = true;
        if (key is "OA" or "OB") draft.Unknown = true;
        // Alt+V pastes an image (PasteText.ImagePasteKey): a prompt of its own.
        else if (key is "v" or "V") draft.Unknown = draft.Wrote = draft.Typed = true;
    }

    static Enter ApplyCharacter(Draft draft, char c, int columns)
    {
        draft.Edited |= c < ' ' && c is not ('\r' or '\n') || c == '\u007f';
        draft.Moved |= c < ' ' && c is not ('\r' or '\n' or '\b' or '\u001b' or '\u0015');
        // Esc, Ctrl+U and Ctrl+Backspace: how much of the text they take is not known.
        draft.TailLost |= c is '\u001b' or '\u0015' or '\b';
        switch (c)
        {
            case '\r':
                var unsure = draft.Edited || draft.Unknown;
                // After a backslash Claude Code adds a line instead: nothing is sent, and the prompt stays.
                var known = !draft.Moved && !draft.TailLost;
                if (known ? draft.Tail.EndsWith('\\') : draft.Backslash)
                {
                    if (known) draft.Tail = draft.Tail[..^1] + "\n";
                    draft.Unknown = draft.Several = true;
                    return Enter.Line;
                }
                var some = draft.Chars > 0;
                // Only the end of the text was edited, and some of it is left: that was sent.
                if (some && known && !draft.Unknown) unsure = false;
                // Sent: the prompt is empty again.
                draft.Chars = 0;
                draft.Unknown = false;
                draft.Edited = false;
                return unsure ? Enter.Maybe : some ? Enter.Sent : Enter.Nothing;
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
                TailDeleted(draft);
                Deleted(draft);
                break;
            case '\u0017' or '\u0016' or '\u0019' or '\u001f' or '\u0010' or '\u000e' or '\u0012' or '\u0013' or '\u0007':
                draft.Unknown = true;
                // Ctrl+V pastes an image; Ctrl+W deletes a word; Ctrl+Y and Ctrl+_ bring back what was cleared, Ctrl+P
                // and Ctrl+N an old prompt, Ctrl+R a found one, Ctrl+S a stashed one, Ctrl+G the editor's text.
                if (c == '\u0016') draft.Wrote = draft.Typed = true;
                break;
            case '\n':
                Write(draft, "\n");
                draft.Several = true;
                break;
            case >= ' ':
                Write(draft, c.ToString());
                draft.Several |= c >= Wide;
                break;
        }
        return Enter.Nothing;
    }

    /// <summary>How much of the end of the text is kept to know what a deletion leaves there.</summary>
    const int TailLength = 100;

    static void Write(Draft draft, string text)
    {
        draft.Chars += text.Length;
        draft.Wrote |= text.Length > 0;
        draft.Typed |= text.Length > 0;
        draft.Backslash |= text.Contains('\\');
        draft.Tail += text;
        if (draft.Tail.Length <= TailLength) return;
        draft.Tail = draft.Tail[^TailLength..];
        draft.Cut = true;
    }

    /// <summary>Backspace at the end of the text. The tail is lost when the deletion reaches what was not kept of it, and when the
    /// client may delete more than one character: pasted text, an emoji, a letter with its accents.</summary>
    static void TailDeleted(Draft draft)
    {
        if (draft.Tail.Length > 0)
        {
            var last = draft.Tail[^1];
            draft.TailLost |= draft.Pasted || char.IsSurrogate(last) || char.GetUnicodeCategory(last)
                is System.Globalization.UnicodeCategory.NonSpacingMark or System.Globalization.UnicodeCategory.EnclosingMark or System.Globalization.UnicodeCategory.Format;
            draft.Tail = draft.Tail[..^1];
        }
        draft.TailLost |= draft.Cut && draft.Tail.Length == 0;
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
    /// whatever it is): a prompt seen empty before a newer key may not be, nor one whose keys still wait for Reframe's message
    /// (<see cref="Defer"/>) or are not written yet, however long that takes. True when it was let go.</summary>
    public static bool ReleaseDraft(string sessionId, DateTimeOffset? lastKey)
    {
        TaskCompletionSource? changed = null;
        lock (Gate)
        {
            if (Drafts.TryGetValue(sessionId, out var draft) && (lastKey is null || draft.LastKey == lastKey && draft.Writes.Count == 0 && !(Sessions.TryGetValue(sessionId, out var held) && (held.Writing || held.Waiting.Count > 0))))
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

    /// <summary>How long after the first empty look was answered the second one is asked (<see cref="FreeIfEmptyAsync"/>).</summary>
    public static readonly TimeSpan LookAgain = TimeSpan.FromSeconds(2);

    /// <summary>Lets go a prompt the keys say holds something when <paramref name="emptyOnScreen"/> finds it empty twice. The host may
    /// have taken the user's last keys together with the first look, before the client could draw them: its answer only proves that
    /// the host has them. The second look is asked <paramref name="again"/> (<see cref="LookAgain"/>) after that answer, and not before
    /// the user's last key is <paramref name="settled"/> ago. Not when a key was pressed or written meanwhile. True when it was let go;
    /// false without a wait when it is seen to hold something.</summary>
    public static async Task<bool> FreeIfEmptyAsync(string sessionId, Func<string, Task<bool>> emptyOnScreen, TimeSpan settled, TimeSpan? again = null)
    {
        if (!HasUnsent(sessionId) || LastUserKey(sessionId) is not { } key || !await emptyOnScreen(sessionId)) return false;
        var (wait, left) = (again ?? LookAgain, key + settled - DateTimeOffset.Now);
        await Task.Delay(left > wait ? left : wait);
        return LastUserKey(sessionId) == key && await emptyOnScreen(sessionId) && ReleaseDraft(sessionId, key);
    }

    /// <summary>Whether the prompt holds what the user wrote and did not send, or is not known.</summary>
    public static bool HasUnsent(string sessionId)
    {
        lock (Gate) return Drafts.TryGetValue(sessionId, out var draft) && (draft.Chars > 0 || draft.Unknown);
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
        lock (Gate)
            Drafts[sessionId] = new Draft { Unknown = true, Wrote = wrote, LastKey = DateTimeOffset.Now, Writes = Drafts.GetValueOrDefault(sessionId)?.Writes ?? new() };
    }

    /// <summary>Whether the user typed or pasted text in the session's terminal since its process started. Never through
    /// what the terminal sends by itself, nor a key that writes nothing (<see cref="LastUserKey"/> tells those).</summary>
    public static bool UserWrote(string sessionId)
    {
        lock (Gate) return Drafts.TryGetValue(sessionId, out var draft) && draft.Wrote;
    }

    /// <summary>When the user last pressed a key in the session's terminal (since its process started), or null. A key counts from
    /// when it was written, and as pressed just now until then. The terminal's reports leave none, though they are followed here too.</summary>
    public static DateTimeOffset? LastUserKey(string sessionId)
    {
        lock (Gate)
            return !Drafts.TryGetValue(sessionId, out var draft) || draft.LastKey == default ? null
                : draft.Writes.Count > 0 ? Later(draft.LastKey) : draft.LastKey;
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

    /// <summary>Whether Reframe is typing into the session now, or the user's input that waited for it (<see cref="Defer"/>) is being written.</summary>
    public static bool Held(string sessionId)
    {
        lock (Gate) return Sessions.ContainsKey(sessionId);
    }

    /// <summary>Whether a message of Reframe's is being typed into the session, or waits to be (<see cref="TakeAsync"/>).</summary>
    public static bool Queued(string sessionId)
    {
        lock (Gate) return Sessions.ContainsKey(sessionId) || Turns.TryGetValue(sessionId, out var turn) && turn.CurrentCount == 0;
    }

    /// <summary>Whether <see cref="TakeAsync"/> would take the session's prompt at once: no other writer has it and the
    /// user does not own it.</summary>
    public static bool Free(string sessionId)
    {
        lock (Gate)
            return !Sessions.ContainsKey(sessionId) && (!Turns.TryGetValue(sessionId, out var turn) || turn.CurrentCount > 0) && Wait(sessionId, DateTimeOffset.Now) is null;
    }

    /// <summary>The sessions where a message waits in <see cref="TakeAsync"/> for a prompt that holds something not sent, or that is not
    /// known.</summary>
    public static List<string> Awaited()
    {
        lock (Gate)
            return Turns.Where(t => t.Value.CurrentCount == 0 && !Sessions.ContainsKey(t.Key) && Wait(t.Key, DateTimeOffset.Now) == Timeout.InfiniteTimeSpan)
                .Select(t => t.Key).ToList();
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
                    // What the user typed behind the last message is still being written.
                    if (Sessions.TryGetValue(sessionId, out var held) && held.Writing) (wait, changed) = (Timeout.InfiniteTimeSpan, held.Ended.Task);
                    else if (Wait(sessionId, DateTimeOffset.Now) is { } left) (wait, changed) = (left, Drafts[sessionId].Changed.Task);
                    else return new Taken(HoldLocked(sessionId), turn);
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
        if (!Sessions.TryGetValue(sessionId, out var held)) Sessions[sessionId] = held = new HeldInput();
        held.Holds++;
        return new Release(sessionId, held);
    }

    /// <summary>Writes what the user's terminal sends: at once, or behind Reframe's message (<see cref="Defer"/>).
    /// <paramref name="keys"/>: what <see cref="NoteUser(string, string, int, bool)"/> said of it.</summary>
    public static void Write(string sessionId, Func<Task> send, bool keys = true)
    {
        if (!Defer(sessionId, send, keys)) _ = StartWrite(sessionId, send, keys);
    }

    /// <summary>Starts one write of the user's input. Until it really ends (written, failed, or its connection gone) no look at the
    /// screen lets the prompt go, and then the last key counts from its end. The task never fails: whoever sent the input is told by
    /// their own.</summary>
    static async Task StartWrite(string sessionId, Func<Task> send, bool keys)
    {
        Unfinished? writes = null;
        lock (Gate)
            if (keys && Drafts.TryGetValue(sessionId, out var draft)) (writes = draft.Writes).Count++;
        try { await send().ConfigureAwait(false); }
        catch (Exception) { }
        if (writes is null) return;
        lock (Gate)
        {
            writes.Count--;
            // Not when a new process runs in the session by now: its prompt knows nothing of this key.
            if (Drafts.TryGetValue(sessionId, out var draft) && draft.Writes == writes) draft.LastKey = Later(draft.LastKey);
        }
    }

    /// <summary>Now, but always after <paramref name="key"/>.</summary>
    static DateTimeOffset Later(DateTimeOffset key) => DateTimeOffset.Now is var now && now > key ? now : key.AddTicks(1);

    /// <summary>True when the input was kept back (it is sent once the hold ends); false when the caller sends it now.</summary>
    public static bool Defer(string sessionId, Func<Task> send, bool keys = true)
    {
        lock (Gate)
        {
            if (!Sessions.TryGetValue(sessionId, out var held)) return false;
            held.Waiting.Add((send, keys));
            return true;
        }
    }

    /// <summary>A session whose input is held: by Reframe's messages, and after the last of them until the input that waited is
    /// written (<see cref="WriteWaitingAsync"/>).</summary>
    sealed class HeldInput
    {
        public int Holds;
        public readonly List<(Func<Task> Send, bool Keys)> Waiting = [];
        public bool Writing;
        public readonly TaskCompletionSource Ended = new(TaskCreationOptions.RunContinuationsAsynchronously);
    }

    sealed class Release(string sessionId, HeldInput held) : IDisposable
    {
        int done;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref done, 1) == 1) return;
            lock (Gate)
            {
                if (--held.Holds > 0 || held.Writing) return;
                if (held.Waiting.Count == 0)
                {
                    End(sessionId, held);
                    return;
                }
                held.Writing = true;
            }
            _ = Task.Run(() => WriteWaitingAsync(sessionId, held));
        }
    }

    static void End(string sessionId, HeldInput held)
    {
        Sessions.Remove(sessionId);
        held.Ended.TrySetResult();
    }

    /// <summary>How long one write of the user's input may take. After one that takes longer the others are only started, in order:
    /// the session is held no longer than this for a write that never ends. It says nothing about the write, which may still
    /// arrive (<see cref="StartWrite"/>).</summary>
    static readonly TimeSpan WriteLimit = TimeSpan.FromSeconds(3);

    /// <summary>Writes the input that waited, and what the user types meanwhile behind it, one after the other. Only then, or
    /// after <see cref="WriteLimit"/>, the session is free.</summary>
    static async Task WriteWaitingAsync(string sessionId, HeldInput held)
    {
        for (var stuck = false; ;)
        {
            (Func<Task> Send, bool Keys) next;
            lock (Gate)
            {
                if (held.Waiting.Count == 0 || held.Holds > 0)
                {
                    held.Writing = false;
                    if (held.Holds == 0) End(sessionId, held);
                    return;
                }
                next = held.Waiting[0];
                held.Waiting.RemoveAt(0);
            }
            var write = StartWrite(sessionId, next.Send, next.Keys);
            if (!stuck) stuck = await Task.WhenAny(write, Task.Delay(WriteLimit)) != write;
        }
    }

    /// <summary>Waits, at most <paramref name="max"/>, until the user's input that waits behind Reframe's messages is written.</summary>
    public static Task WrittenAsync(TimeSpan max)
    {
        Task[] writes;
        lock (Gate) writes = Sessions.Values.Where(h => h.Writing || h.Waiting.Count > 0).Select(h => h.Ended.Task).ToArray();
        return writes.Length == 0 ? Task.CompletedTask : Task.WhenAny(Task.WhenAll(writes), Task.Delay(max));
    }
}
