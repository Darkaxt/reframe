using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What Reframe puts in a prompt, compared with what stands there. The clients wrap a text, blank its tabs, and show a long
/// paste as a mark of its own (seen in Claude Code 2.1.358 and Antigravity CLI 1.6.5): so blanks do not count, and such a mark counts
/// only with this text's own number of lines or characters.</summary>
/// <param name="Text">What is typed; empty for images alone.</param>
/// <param name="Images">How many images stand before it.</param>
public sealed partial record SentText(string Text, int Images = 0)
{
    const char Picture = '\uFFFC';

    /// <summary>The first message of a new Gemini thread, which only brings its tools up.</summary>
    public const string Starting = "[Reframe: this thread is starting. Reply with the single word ready and do nothing else; your task comes in the next message.]";

    public bool IsCommand => Text.StartsWith('/');

    /// <summary>Whether only the client's submit event or a turn in the conversation tells that it arrived (<see cref="UnsureDelivery"/>). The two
    /// exceptions are here and nowhere else: a command, for which no event comes, and the starting message, which does no harm when it is given
    /// twice. For them a prompt that is empty after the Enter is enough.</summary>
    public bool NeedsProof => !IsCommand && Text != Starting;

    [GeneratedRegex(@"\[Image\s*#\d+\]")] private static partial Regex ImageMark();
    // Claude Code: "[Pasted text #1 +3 lines]", without a count for one line. Gemini's client: "+4 lines" for the same text.
    [GeneratedRegex(@"^\[Pastedtext#\d+(?:\+(\d+)lines?)?\]$")] private static partial Regex PasteMark();
    // Gemini's client, for one long line. With its blanks, as only they part the two numbers.
    [GeneratedRegex(@"^\s*\[Pasted\s+text\s+#\d+\s+(\d+)\s*chars\]\s*$")] private static partial Regex LongLineMark();

    readonly string whole = new string(Picture, Images) + Key(Text);
    readonly int breaks = Text.Replace("\r\n", "\n").Count(c => c is '\n' or '\r');

    /// <summary>The characters of a text that a screen shows for certain: no blanks, no accents or invisible marks of their own, and one
    /// character for each image's mark.</summary>
    public static string Key(string text)
    {
        text = ImageMark().Replace(text, Picture.ToString());
        try
        {
            text = text.Normalize(NormalizationForm.FormD);
        }
        catch (ArgumentException)
        {
            // Half a character in it: compared as it is.
        }
        var key = new StringBuilder(text.Length);
        foreach (var c in text)
            if (!char.IsWhiteSpace(c) && char.GetUnicodeCategory(c) is not (UnicodeCategory.Control or UnicodeCategory.Format or UnicodeCategory.NonSpacingMark or UnicodeCategory.EnclosingMark))
                key.Append(c);
        return key.ToString();
    }

    /// <summary>Whether the prompt holds all of it and nothing else. Of a prompt cropped at its top, which its client says, the end is
    /// seen: the rest has to fit in the rows that are not. Images cannot be counted there.</summary>
    public bool StandsIn(ClientScreen.Look look)
    {
        var shown = Key(look.Text);
        if (look.At == Standing.Cropped)
            return Images == 0 && shown.Length > 0 && whole.EndsWith(shown, StringComparison.Ordinal) && whole.Length - shown.Length is > 0 and var hidden && hidden <= look.HiddenCells;
        return look.At == Standing.Prompt && whole.Length > 0 && (shown == whole || Collapsed(shown, look.Text));
    }

    /// <summary>Whether the prompt begins with its images, whatever stands behind them.</summary>
    public bool ImagesIn(ClientScreen.Look look) => Images == 0 || Key(look.Text).StartsWith(new string(Picture, Images), StringComparison.Ordinal);

    /// <summary>Whether what stands in the prompt can be the rest of it while it is cleared, which takes the end first. That says nothing before
    /// Reframe has begun to clear it: a shorter text can be anyone's (<see cref="UnsureDelivery.Holds"/>).</summary>
    public bool RestIn(ClientScreen.Look look)
    {
        var shown = Key(look.Text);
        if (shown.Length == 0) return false;
        if (look.At == Standing.Cropped) return Images == 0 && whole.Length > 0 && whole.IndexOf(shown, 1, StringComparison.Ordinal) is > 0 and var hidden && hidden <= look.HiddenCells;
        return look.At == Standing.Prompt && whole.StartsWith(shown, StringComparison.Ordinal);
    }

    /// <summary>Its lines as they are compared: blanks do not count, nor lines without anything else.</summary>
    static List<string> Lines(string text, bool pictures) =>
        [.. text.Split('\n', '\r').Select(l => pictures ? Key(l).TrimStart(Picture) : Key(l)).Where(l => l.Length > 0)];

    /// <summary>Whether a prompt that a client says it took is this one: all its lines, whole and one after the other (#929). Beside them other lines
    /// can stand, as a client joins what waits in its queue line by line, and sets a paste apart with tags on lines of their own. A line that only
    /// contains it is another message. Images are marks before the text; images alone: just so many, and no words.</summary>
    public bool IsIn(string? submitted)
    {
        if (submitted is null || whole.Length == 0) return false;
        var plain = PastedText.Apart(submitted);
        if (whole.Length == Images) return ImageMark().Count(plain) == Images && string.IsNullOrWhiteSpace(ImageMarks.Words(plain, Images));
        if (Images > ImageMark().Count(plain)) return false;
        // As it was written too: the text can have such tags of its own.
        return Among(Lines(plain, Images > 0)) || Among(Lines(submitted, Images > 0));
    }

    bool Among(List<string> said)
    {
        var mine = Lines(Text, Images > 0);
        for (var at = 0; at + mine.Count <= said.Count; at++)
            if (mine.SequenceEqual(said.Skip(at).Take(mine.Count))) return mine.Count > 0;
        return false;
    }

    bool Collapsed(string shown, string text)
    {
        if (Text.Length == 0) return false;
        if (Images == 0 && LongLineMark().Match(text) is { Success: true } line) return int.TryParse(line.Groups[1].Value, out var length) && Math.Abs(length - Text.Length) <= breaks + 2;
        if (!shown.StartsWith(new string(Picture, Images), StringComparison.Ordinal) || PasteMark().Match(shown[Images..]) is not { Success: true } mark) return false;
        if (!mark.Groups[1].Success) return breaks == 0;
        return int.TryParse(mark.Groups[1].Value, out var lines) && lines - breaks is 0 or 1;
    }
}
