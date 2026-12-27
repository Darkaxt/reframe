using System.Net;
using System.Text;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>A run of inline text and its style. Link is the address or path it leads to; Image the picture it stands for
/// (Text is then its description).</summary>
public sealed record MdSpan(string Text, bool Bold = false, bool Code = false, string? Link = null, bool Italic = false, bool Strike = false, string? Image = null);

public static partial class MarkdownLite
{
    [GeneratedRegex(@"\G&(?:#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6}|[a-zA-Z][a-zA-Z0-9]{1,31});")] private static partial Regex Entity();
    [GeneratedRegex(@"\G<(?:(https?://[^\s<>]+)|([\w.+-]+@[\w-]+(?:\.[\w-]+)+))>")] private static partial Regex Address();
    [GeneratedRegex(@"\G<br\s*/?>", RegexOptions.IgnoreCase)] private static partial Regex Break();

    /// <summary>A piece of the line while it is read: text, or a run of marks that may still open or close a style.</summary>
    sealed class Piece
    {
        public string Text = "";
        public char Mark;
        /// <summary>The marks not used yet, and how many the run had.</summary>
        public int Count, Size;
        public bool Opens, Closes, Code;
        public string? Link, Image;
        // Styles that start before this piece and that end after it.
        public int BoldOn, BoldOff, ItalicOn, ItalicOff, StrikeOn, StrikeOff;
    }

    /// <summary>The inline Markdown of a paragraph, a heading or a cell. Reading takes time linear in the text's length, also
    /// for thousands of marks that never close.</summary>
    public static List<MdSpan> Spans(string text, bool html)
    {
        var was = tagsAreText;
        tagsAreText = !html;
        try
        {
            return Spans(text);
        }
        finally
        {
            tagsAreText = was;
        }
    }

    public static List<MdSpan> Spans(string text)
    {
        var pieces = new List<Piece>();
        var plain = new StringBuilder();
        var brackets = new List<(int Piece, bool Image)>();
        var unclosed = new HashSet<int>();
        void Plain()
        {
            if (plain.Length > 0) pieces.Add(new Piece { Text = plain.ToString() });
            plain.Clear();
        }
        var word = 0; // where the current word starts
        for (var i = 0; i < text.Length;)
        {
            var c = text[i];
            if (char.IsWhiteSpace(c)) word = i + 1;
            if (c == '\n')
            {
                // Two spaces or a backslash before the end of a line only ask for the break every line end has here.
                while (plain.Length > 0 && plain[^1] == ' ') plain.Length--;
                plain.Append('\n');
                i++;
            }
            else if (c == '\\' && i + 1 < text.Length && text[i + 1] == '\n') i++;
            else if (c == '\\' && i + 1 < text.Length && char.IsAscii(text[i + 1]) && (char.IsPunctuation(text[i + 1]) || char.IsSymbol(text[i + 1])) && !InPath(text, word, i))
            {
                plain.Append(text[i + 1]);
                i += 2;
            }
            else if (c == '`')
            {
                var n = Run(text, i);
                var end = unclosed.Contains(n) ? -1 : ClosingTicks(text, i + n, n);
                if (end < 0)
                {
                    unclosed.Add(n);
                    plain.Append('`', n);
                    i += n;
                    continue;
                }
                Plain();
                var code = text[(i + n)..end].Replace('\n', ' ');
                if (code.Length > 2 && code[0] == ' ' && code[^1] == ' ' && code.Trim().Length > 0) code = code[1..^1];
                pieces.Add(new Piece { Text = code, Code = true });
                i = end + n;
            }
            else if (c == '&' && Entity().Match(text, i) is { Success: true } entity)
            {
                var decoded = WebUtility.HtmlDecode(entity.Value);
                plain.Append(decoded == "\0" ? entity.Value : decoded);
                i += entity.Length;
            }
            else if (c == '<' && !tagsAreText && Break().Match(text, i) is { Success: true } br)
            {
                plain.Append('\n');
                i += br.Length;
            }
            else if (c == '<' && Address().Match(text, i) is { Success: true } address)
            {
                Plain();
                pieces.Add(address.Groups[1].Success ? new Piece { Text = address.Groups[1].Value, Link = address.Groups[1].Value }
                    : new Piece { Text = address.Groups[2].Value, Link = "mailto:" + address.Groups[2].Value });
                i += address.Length;
            }
            else if (c == 'h' && (i == 0 || !char.IsLetterOrDigit(text[i - 1])) && WebAddress(text, i) is { } length)
            {
                Plain();
                pieces.Add(new Piece { Text = text.Substring(i, length), Link = text.Substring(i, length) });
                i += length;
            }
            else if (c is '*' or '_' or '~')
            {
                var n = Run(text, i);
                if (c == '~' && n != 2) plain.Append(c, n);
                else
                {
                    Plain();
                    pieces.Add(MarksAt(text, i, n));
                }
                i += n;
            }
            else if (c == '[' || c == '!' && i + 1 < text.Length && text[i + 1] == '[')
            {
                Plain();
                brackets.Add((pieces.Count, c == '!'));
                pieces.Add(new Piece { Text = c == '!' ? "![" : "[" });
                i += c == '!' ? 2 : 1;
            }
            else if (c == ']' && brackets.Count > 0)
            {
                Plain();
                var (open, image) = brackets[^1];
                brackets.RemoveAt(brackets.Count - 1);
                if (Target(text, i + 1) is not { } target)
                {
                    plain.Append(']');
                    i++;
                    continue;
                }
                Style(pieces, open + 1);
                if (image)
                {
                    var alt = string.Concat(pieces.Skip(open + 1).Select(p => p.Text));
                    pieces.RemoveRange(open, pieces.Count - open);
                    pieces.Add(new Piece { Text = alt, Image = target.Address });
                }
                else
                {
                    pieces[open].Text = "";
                    for (var k = open + 1; k < pieces.Count; k++) pieces[k].Link = target.Address;
                    // A link holds no other link: the brackets before it stay text.
                    brackets.RemoveAll(b => !b.Image);
                }
                i = target.End;
            }
            else
            {
                plain.Append(c);
                i++;
            }
        }
        Plain();
        Style(pieces, 0);
        return Joined(pieces);
    }

    static int Run(string text, int at)
    {
        var end = at;
        while (end < text.Length && text[end] == text[at]) end++;
        return end - at;
    }

    static int ClosingTicks(string text, int from, int n)
    {
        for (var i = text.IndexOf('`', from); i >= 0; i = text.IndexOf('`', i))
        {
            var run = Run(text, i);
            if (run == n) return i;
            i += run;
            if (i >= text.Length) break;
        }
        return -1;
    }

    /// <summary>A backslash in a Windows path (C:\_build, \\server\$share) is the path's, not an escape.</summary>
    static bool InPath(string text, int word, int at)
    {
        while (word < at && text[word] is '(' or '"' or '\'' or '[' or '*' or '_') word++;
        return at - word >= 2 && char.IsAsciiLetter(text[word]) && text[word + 1] == ':' || word + 1 < text.Length && text[word] == '\\' && text[word + 1] == '\\' && word + 2 < text.Length && char.IsLetterOrDigit(text[word + 2]);
    }

    /// <summary>The length of the web address at <paramref name="at"/>, or null.</summary>
    static int? WebAddress(string text, int at)
    {
        var scheme = string.CompareOrdinal(text, at, "https://", 0, 8) == 0 ? 8 : string.CompareOrdinal(text, at, "http://", 0, 7) == 0 ? 7 : 0;
        if (scheme == 0) return null;
        var stop = at + scheme;
        var (open, shut) = (0, 0);
        for (; stop < text.Length && !char.IsWhiteSpace(text[stop]) && text[stop] is not ('<' or '>' or '"' or '`' or ']'); stop++)
            if (text[stop] == '(') open++;
            else if (text[stop] == ')') shut++;
        // A sentence's full stop, a closing bracket or the marks around the address are not part of it.
        while (stop > at + scheme && (text[stop - 1] is '.' or ',' or ';' or ':' or '!' or '?' or '*' or '_' or '~' or '\'' || text[stop - 1] == ')' && shut > open))
            if (text[--stop] == ')') shut--;
        return stop > at + scheme ? stop - at : null;
    }

    /// <summary>"(address "title")" at <paramref name="at"/>: the address, and where the text goes on.</summary>
    static (string Address, int End)? Target(string text, int at)
    {
        if (at >= text.Length || text[at] != '(') return null;
        var limit = Math.Min(text.Length, at + 2100);
        var i = at + 1;
        while (i < limit && text[i] is ' ' or '\n') i++;
        var address = new StringBuilder();
        if (i < limit && text[i] == '<')
        {
            for (i++; i < limit && text[i] is not ('>' or '\n'); i++) address.Append(text[i]);
            if (i >= limit || text[i] != '>') return null;
            i++;
        }
        else
            for (var depth = 0; i < limit && !char.IsWhiteSpace(text[i]); i++)
            {
                if (text[i] == '(') depth++;
                else if (text[i] == ')' && depth-- == 0) break;
                if (text[i] == '\\' && i + 1 < limit && text[i + 1] is '(' or ')' or '_' or '*' && !InPath(text, at + 1, i)) i++;
                address.Append(text[i]);
            }
        while (i < limit && text[i] is ' ' or '\n') i++;
        if (i < limit && text[i] is '"' or '\'')
        {
            var close = text.IndexOf(text[i], i + 1, limit - i - 1);
            if (close < 0) return null;
            i = close + 1;
            while (i < limit && text[i] is ' ' or '\n') i++;
        }
        return i < limit && text[i] == ')' && address.Length > 0 ? (address.ToString(), i + 1) : null;
    }

    // ---------- bold, italic, strikethrough (CommonMark's delimiter runs) ----------

    static Piece MarksAt(string text, int at, int n)
    {
        var before = at == 0 ? ' ' : text[at - 1];
        var after = at + n >= text.Length ? ' ' : text[at + n];
        static bool Sign(char c) => char.IsPunctuation(c) || char.IsSymbol(c);
        var left = !char.IsWhiteSpace(after) && (!Sign(after) || char.IsWhiteSpace(before) || Sign(before));
        var right = !char.IsWhiteSpace(before) && (!Sign(before) || char.IsWhiteSpace(after) || Sign(after));
        var word = text[at] == '_'; // snake_case_names have no styles
        return new Piece { Mark = text[at], Count = n, Size = n, Opens = left && (!word || !right || Sign(before)), Closes = right && (!word || !left || Sign(after)) };
    }

    /// <summary>Pairs the marks from piece <paramref name="from"/> on; those left over become text.</summary>
    static void Style(List<Piece> pieces, int from)
    {
        var openers = new List<Piece>();
        // How far down the stack a mark of this kind has already been looked for in vain.
        var floor = new Dictionary<(char, bool, int), int>();
        for (var k = from; k < pieces.Count; k++)
        {
            var piece = pieces[k];
            if (piece.Mark == 0) continue;
            while (piece.Closes && piece.Count > 0)
            {
                var kind = (piece.Mark, piece.Opens, piece.Size % 3);
                var bottom = Math.Min(floor.GetValueOrDefault(kind), openers.Count);
                var at = openers.Count - 1;
                while (at >= bottom && !(openers[at].Mark == piece.Mark && Pairs(openers[at], piece))) at--;
                if (at < bottom)
                {
                    floor[kind] = openers.Count;
                    break;
                }
                var opener = openers[at];
                var used = opener.Count >= 2 && piece.Count >= 2 ? 2 : 1;
                if (piece.Mark == '~')
                {
                    opener.StrikeOn++;
                    piece.StrikeOff++;
                }
                else if (used == 2)
                {
                    opener.BoldOn++;
                    piece.BoldOff++;
                }
                else
                {
                    opener.ItalicOn++;
                    piece.ItalicOff++;
                }
                opener.Count -= used;
                piece.Count -= used;
                openers.RemoveRange(at + 1, openers.Count - at - 1);
                if (opener.Count == 0) openers.RemoveAt(at);
            }
            if (piece.Opens && piece.Count > 0) openers.Add(piece);
        }
        for (var k = from; k < pieces.Count; k++)
            if (pieces[k] is { Mark: not '\0' } left)
            {
                left.Text = new string(left.Mark, left.Count);
                left.Mark = '\0';
            }
    }

    static bool Pairs(Piece opener, Piece closer) =>
        !((opener.Closes || closer.Opens) && (opener.Size + closer.Size) % 3 == 0 && !(opener.Size % 3 == 0 && closer.Size % 3 == 0));

    static List<MdSpan> Joined(List<Piece> pieces)
    {
        var spans = new List<MdSpan>();
        var (bold, italic, strike) = (0, 0, 0);
        void Add(MdSpan span)
        {
            if (spans.Count > 0 && span.Image is null && !span.Code && spans[^1] with { Text = "" } == span with { Text = "" }) spans[^1] = spans[^1] with { Text = spans[^1].Text + span.Text };
            else spans.Add(span);
        }
        foreach (var p in pieces)
        {
            bold -= p.BoldOff;
            italic -= p.ItalicOff;
            strike -= p.StrikeOff;
            // A run's own left-over marks stand between what it closed and what it opened.
            if (p.Text.Length > 0 || p.Image is not null) Add(new MdSpan(p.Text, bold > 0, p.Code, p.Link, italic > 0, strike > 0, p.Image));
            bold += p.BoldOn;
            italic += p.ItalicOn;
            strike += p.StrikeOn;
        }
        return spans;
    }
}
