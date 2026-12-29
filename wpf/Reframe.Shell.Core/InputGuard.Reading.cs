namespace Reframe.Shell.Core;

/// <summary>Reading what a terminal sends into its keys, pastes and reports; what they do to the prompt is
/// <see cref="Apply"/>'s.</summary>
public static partial class InputGuard
{
    /// <summary>What a piece of the input is: nothing of the user's (a report, or one whose rest is still to come), a paste's
    /// text, a CSI key (its parameters and final byte), a key with Alt (or ESC O and its letter), one character, or a key that does nothing by itself (Shift, one coming up).</summary>
    enum PieceKind { None, Paste, Sequence, Alt, Character, Idle }

    /// <param name="Next">Where the next piece starts.</param>
    /// <param name="Split">The escape sequence the input ends in, which the next input may complete.</param>
    readonly record struct Piece(PieceKind Kind, string Text, int Next, string Split = "");

    /// <summary>The piece of the input at <paramref name="at"/>. <paramref name="joined"/>: the input starts with what the last one
    /// ended in, so a sequence without its end is not waited for again.</summary>
    static Piece Read(string data, int at, bool joined)
    {
        var c = data[at];
        if (c != '\u001b' || at + 1 >= data.Length) return new(PieceKind.Character, c.ToString(), at + 1, c == '\u001b' ? "\u001b" : "");
        var next = data[at + 1];
        if (next == '[') return ReadSequence(data, at, joined);
        var split = "";
        // An OSC, DCS, APC or PM string up to its BEL or ST: the terminal's answer to a query (agy asks for the background
        // colour as it starts), not the user writing. Without its end it is Alt+key.
        if (next is ']' or 'P' or '_' or '^')
        {
            var bel = next == ']' ? data.IndexOf('\u0007', at + 2) : -1;
            var st = data.IndexOf("\u001b\\", at + 2, StringComparison.Ordinal);
            var stop = bel >= 0 && (st < 0 || bel < st) ? bel : st >= 0 ? st + 1 : -1;
            if (stop >= 0) return new(PieceKind.None, "", stop + 1);
            if (!joined) split = data[at..];
            if (split.Length > 2) return new(PieceKind.None, "", data.Length, split);
        }
        var length = next == 'O' && at + 2 < data.Length ? 2 : 1;
        return new(PieceKind.Alt, data.Substring(at + 1, length), at + 1 + length, split);
    }

    /// <summary>CSI: parameters, then a final byte. A paste's text counts as written.</summary>
    static Piece ReadSequence(string data, int at, bool joined)
    {
        var end = at + 2;
        while (end < data.Length && data[end] is < '@' or > '~') end++;
        var sequence = data[(at + 2)..Math.Min(end + 1, data.Length)];
        if (sequence == "200~")
        {
            var close = data.IndexOf("\u001b[201~", end + 1, StringComparison.Ordinal);
            return close < 0 ? new(PieceKind.Paste, data[(end + 1)..], data.Length) : new(PieceKind.Paste, data[(end + 1)..close], close + 6);
        }
        var split = end >= data.Length && !joined ? data[at..] : "";
        if (split.Length > 0 && sequence.Length > 0) return new(PieceKind.None, "", data.Length, split);
        // Mouse and focus reports are not the user writing, nor the terminal's answers to the program's queries: device
        // attributes and modes (?…c, >…c, ?…$y, ?…u), the cursor's position (…;…R), status (…n), window reports (…t),
        // attributes, modes and parameters without a mark (…c, …$y, …x).
        if (sequence.StartsWith('<') || sequence.StartsWith('M') || sequence is "I" or "O"
            || sequence.Length > 0 && sequence[0] is '?' or '>' or '='
            || sequence.EndsWith('R') && sequence.Contains(';') || sequence.EndsWith('n') || sequence.EndsWith('t')
            || sequence.EndsWith('c') || sequence.EndsWith('y') || sequence.EndsWith('x')) return new(PieceKind.None, "", end + 1);
        if (IdleKey(sequence)) return new(PieceKind.Idle, "", end + 1);
        return (PlainKey(sequence) ?? ConsoleKey(sequence)) is { } plain ? Read(plain, 0, joined) with { Next = end + 1 }
            : new(PieceKind.Sequence, sequence, end + 1, split);
    }

    /// <summary>What a key of the client's keyboard mode (ESC[>5u: code:shifted:base;modifiers u) sends without that mode, so
    /// that it means the same here; null for one that only moves or edits (Esc, Alt with a letter). Letters, Enter,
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
            9 when modifiers == 0 => "\t",
            127 when alt => "\u001b\u007f",
            127 => ctrl ? "\b" : "\u007f",
            'v' when alt && !ctrl => "\u001bv",
            'f' when alt && !ctrl && !shift => "\u001bf",
            >= 'a' and <= 'z' when ctrl && !alt => ((char)(code & 0x1f)).ToString(),
            // Ctrl with a sign may be the client's undo (Ctrl+_), whichever key the layout has it on.
            > ' ' and < 127 when ctrl && !alt => "\u001f",
            >= 57399 and <= 57413 when !alt && !ctrl => "0123456789./*-+"[code - 57399].ToString(),
            57418 => modifiers == 0 ? "\u001b[C" : $"\u001b[1;{modifiers + 1}C",
            57419 when modifiers == 0 => "\u001b[A",
            57420 when modifiers == 0 => "\u001b[B",
            57426 when modifiers == 0 => "\u001b[3~",
            _ => null,
        };
    }

    /// <summary>Whether a key event of the Windows console's own form (<see cref="ConsoleKey"/>) is a key coming up, or Shift, Ctrl,
    /// Alt, Caps Lock, Num Lock, Scroll Lock or a Windows key going down.</summary>
    static bool IdleKey(string sequence) => sequence.EndsWith('_') && sequence[..^1].Split(';') is [var key, _, _, var down, ..]
        && (down == "0" || key is "16" or "17" or "18" or "20" or "91" or "92" or "144" or "145");

    /// <summary>What a key event of the Windows console's own form (Vk;Sc;Uc;Kd;Cs;Rc_, which the ConPTY asks for until the client
    /// sets its own keyboard mode) sends without that form: its character as the key goes down, or Right. Null for a key that has
    /// none (another arrow, Alt with a letter).</summary>
    static string? ConsoleKey(string sequence)
    {
        if (!sequence.EndsWith('_') || sequence[..^1].Split(';') is not [var key, _, var unicode, "1", .. var rest]) return null;
        if (key == "39" && unicode == "0") return "\u001b[C";
        if (!ushort.TryParse(unicode, out var code) || code is 0 or '\u001b') return null;
        var shift = rest is [var pressed, ..] && int.TryParse(pressed, out var keys) && (keys & 16) != 0;
        // Alt without Ctrl (both together are AltGr, which writes).
        var alt = rest is [var held, ..] && int.TryParse(held, out var state) && (state & 3) != 0 && (state & 12) == 0;
        return (char)code switch
        {
            '\r' when alt => TerminalKeys.Newline,
            '\b' when alt => "\u001b\u007f",
            'v' or 'V' when alt => "\u001bv",
            'f' when alt => "\u001bf",
            '\t' when shift => "\u001b[Z",
            _ when alt => null,
            // The console's Backspace; with Ctrl it is DEL there, the other way round than in a terminal.
            '\b' => "\u007f",
            '\u007f' => "\b",
            var c => c.ToString(),
        };
    }
}
